//! Vivado Block Design (`.bd`) parser and SystemVerilog netlist generator.
//!
//! Supports both Vivado JSON `.bd` (2018.3+) and legacy IP-XACT XML `.bd`
//! (`<bd:repository>` / `<spirit:design>`), expanding interface buses and
//! emitting synthesizable SystemVerilog modules for the BD top and common
//! infrastructure/peripheral IPs (`processing_system7`, `proc_sys_reset`,
//! `axi_interconnect`, `smartconnect`, `axi_gpio`, `axi_uartlite`,
//! `axi_bram_ctrl`, `axi_timer`, `axi_dma`, `xlconstant`, `xlconcat`,
//! `xlslice`, `util_vector_logic`, `util_reduced_logic`, and delegated IP
//! cores via [`crate::ip`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

/// A compiled block design ready to join synthesis.
#[derive(Debug, Clone)]
pub struct BuiltBd {
    /// Top-level block design module name (e.g. `design_1`).
    pub module: String,
    /// Complete SystemVerilog containing all generated sub-modules + top BD.
    pub sv: String,
    /// Top-level input/inout port names (for VHDL mixed-source registration).
    pub inputs: Vec<String>,
    /// Top-level output/inout port names (for VHDL mixed-source registration).
    pub outputs: Vec<String>,
    /// Names of generated IP sub-modules replaced by this BD.
    pub components: Vec<String>,
    /// User-facing informational notes (e.g. omitted ILA/PS dedicated notes).
    pub note: String,
}

/// Whether `path` is a Vivado auto-generated netlist for `bd` (e.g. `design_1.v`
/// or `.../bd/design_1/synth/design_1.v` or generated sub-IPs), rather than a
/// user top wrapper (`design_1_wrapper.v`) or user `module_ref` source.
pub fn generated_for(path: &str, bd: &BuiltBd) -> bool {
    let p = Path::new(path);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let bd_low = bd.module.to_ascii_lowercase();
    if stem == bd_low {
        return true;
    }
    if bd.components.iter().any(|c| c.eq_ignore_ascii_case(&stem)) {
        return true;
    }
    // Never drop user *_wrapper.{v,sv,vhd}!
    if stem == format!("{bd_low}_wrapper") {
        return false;
    }
    let comps: Vec<String> = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    // Generated BD sub-IP folders live under .../bd/<bd>/ip/... or .../bd/<bd>/ipshared/... or .../bd/<bd>/synth/...
    if let Some(pos) = comps.iter().position(|c| c == &bd_low) {
        if pos > 0 && comps[pos - 1] == "bd" {
            let tail = &comps[pos + 1..];
            return tail.first().is_some_and(|t| matches!(t.as_str(), "ip" | "ipshared" | "synth" | "sim"));
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortDir {
    In,
    Out,
    InOut,
}

#[derive(Clone, Debug)]
struct BdPort {
    dir: PortDir,
    left: Option<i32>,
    right: Option<i32>,
    ps7_dedicated: bool,
}

impl BdPort {
    fn new(dir: PortDir, left: Option<i32>, right: Option<i32>) -> Self {
        Self {
            dir,
            left,
            right,
            ps7_dedicated: false,
        }
    }

    fn sized(dir: PortDir, w: u32) -> Self {
        Self::new(dir, (w > 1).then_some(w as i32 - 1), (w > 1).then_some(0))
    }

    fn width(&self) -> u32 {
        match (self.left, self.right) {
            (Some(l), Some(r)) => (l - r).unsigned_abs() + 1,
            _ => 1,
        }
    }

    fn decl(&self, name: &str) -> String {
        let dir = match self.dir {
            PortDir::In => "input",
            PortDir::Out => "output",
            PortDir::InOut => "inout",
        };
        let attr = if self.ps7_dedicated {
            "(* PS7_DEDICATED = \"TRUE\" *) "
        } else {
            ""
        };
        match (self.left, self.right) {
            (Some(l), Some(r)) if l != r => format!("{attr}{dir} [{l}:{r}] {name}"),
            _ => format!("{attr}{dir} {name}"),
        }
    }
}

#[derive(Clone, Debug)]
struct BdIfPort {
    mode: String, // "Master" | "Slave" | "Monitor"
    vlnv: String,
    params: HashMap<String, String>,
}

#[derive(Clone, Debug)]
struct BdComp {
    name: String,
    vlnv: String,
    xci_name: String,
    params: HashMap<String, String>,
    ports: BTreeMap<String, BdPort>,
    if_ports: BTreeMap<String, BdIfPort>,
    sub_design: Option<Box<BdDesign>>,
}

impl BdComp {
    fn ip_kind(&self) -> &str {
        let mut parts = self.vlnv.split(':');
        let _vendor = parts.next();
        let lib = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if lib == "module_ref" {
            "__module_ref__"
        } else {
            name
        }
    }

    fn module_ref_name(&self) -> Option<&str> {
        let mut parts = self.vlnv.split(':');
        let _vendor = parts.next()?;
        let lib = parts.next()?;
        let name = parts.next()?;
        (lib == "module_ref").then_some(name)
    }

    fn param_str(&self, key: &str) -> Option<&str> {
        self.params
            .get(key)
            .or_else(|| {
                self.params
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v)
            })
            .map(String::as_str)
    }

    fn param_u64(&self, key: &str, default: u64) -> u64 {
        self.param_str(key)
            .and_then(|s| parse_num_u64(s.trim()))
            .unwrap_or(default)
    }

    fn param_bool(&self, key: &str, default: bool) -> bool {
        match self.param_str(key).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("1" | "true" | "yes") => true,
            Some("0" | "false" | "no") => false,
            _ => default,
        }
    }
}

#[derive(Clone, Debug)]
struct BdNet {
    name: String,
    ports: Vec<String>, // "comp/pin" or "top_port"
}

#[derive(Clone, Debug)]
struct BdIfNet {
    name: String,
    endpoints: Vec<String>, // "comp/if" or "top_if"
}

#[derive(Clone, Debug)]
struct AddrSeg {
    _master: String,
    target: String, // e.g. "/axi_gpio_0/S_AXI/Reg"
    offset: u64,
    range: u64,
}

#[derive(Clone, Debug)]
struct BdDesign {
    name: String,
    ports: BTreeMap<String, BdPort>,
    if_ports: BTreeMap<String, BdIfPort>,
    components: BTreeMap<String, BdComp>,
    nets: Vec<BdNet>,
    if_nets: Vec<BdIfNet>,
    addr_segs: Vec<AddrSeg>,
}

fn parse_num_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if let Some(k) = t.strip_suffix('K').or_else(|| t.strip_suffix('k')) {
        k.trim().parse::<u64>().ok().map(|v| v * 1024)
    } else if let Some(m) = t.strip_suffix('M').or_else(|| t.strip_suffix('m')) {
        m.trim().parse::<u64>().ok().map(|v| v * 1024 * 1024)
    } else if let Some(g) = t.strip_suffix('G').or_else(|| t.strip_suffix('g')) {
        g.trim().parse::<u64>().ok().map(|v| v * 1024 * 1024 * 1024)
    } else {
        t.parse::<u64>().ok()
    }
}

/// Parse a `.bd` file (JSON or XML) and synthesize SystemVerilog modules.
pub fn from_bd(text: &str, file: &str, part: Option<&str>) -> Result<BuiltBd, String> {
    let clean = text.trim_start_matches('\u{feff}').trim_start();
    let fallback_name = Path::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bd_top".to_string());

    let design = if clean.starts_with('{') {
        parse_json_bd(clean, &fallback_name).map_err(|e| format!("{file}: {e}"))?
    } else if clean.starts_with('<') {
        parse_xml_bd(clean, &fallback_name).map_err(|e| format!("{file}: {e}"))?
    } else {
        return Err(format!("{file}: unrecognized .bd format (expected JSON or XML)"));
    };

    if has_ps7(&design) {
        match crate::ps7::sv_ports() {
            Ok(ports) => helion_sv::v2::mem::register_prim("PS7", &ports),
            Err(e) => return Err(format!("{file}: PS7 ports unavailable: {e}")),
        }
    }

    let mut sv = String::new();
    let mut emitted_mods = HashSet::new();
    let mut components = Vec::new();
    let mut notes = Vec::new();
    let top_ports = emit_bd_hierarchy(&design, part, &mut emitted_mods, &mut components, &mut notes, &mut sv)?;
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for (n, p) in &top_ports {
        match p.dir {
            PortDir::In => inputs.push(n.clone()),
            PortDir::Out => outputs.push(n.clone()),
            PortDir::InOut => {
                inputs.push(n.clone());
                outputs.push(n.clone());
            }
        }
    }

    Ok(BuiltBd {
        module: design.name,
        sv,
        inputs,
        outputs,
        components,
        note: notes.join("; "),
    })
}

fn has_ps7(d: &BdDesign) -> bool {
    d.components.values().any(|c| {
        c.ip_kind() == "processing_system7"
            || c.sub_design.as_ref().is_some_and(|sd| has_ps7(sd))
    })
}

// ---------------------------------------------------------------------------
// JSON .bd Parser (Vivado 2018.3+)
// ---------------------------------------------------------------------------

fn json_param_map(v: &serde_json::Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (k, pv) in obj {
        if let Some(s) = pv.get("value").and_then(|x| x.as_str()) {
            out.insert(k.clone(), s.to_string());
        } else if let Some(s) = pv.as_str() {
            out.insert(k.clone(), s.to_string());
        } else if let Some(n) = pv.get("value").and_then(|x| x.as_i64()) {
            out.insert(k.clone(), n.to_string());
        } else if let Some(b) = pv.get("value").and_then(|x| x.as_bool()) {
            out.insert(k.clone(), b.to_string());
        }
    }
    out
}

fn json_ports(v: &serde_json::Value) -> BTreeMap<String, BdPort> {
    let mut out = BTreeMap::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (name, pv) in obj {
        let dir = match pv.get("direction").and_then(|x| x.as_str()).unwrap_or("I") {
            "O" | "out" => PortDir::Out,
            "IO" | "inout" => PortDir::InOut,
            _ => PortDir::In,
        };
        let left = pv
            .get("left")
            .and_then(|x| x.as_str().and_then(|s| s.parse().ok()).or_else(|| x.as_i64().map(|n| n as i32)));
        let right = pv
            .get("right")
            .and_then(|x| x.as_str().and_then(|s| s.parse().ok()).or_else(|| x.as_i64().map(|n| n as i32)));
        out.insert(name.clone(), BdPort::new(dir, left, right));
    }
    out
}

fn json_if_ports(v: &serde_json::Value) -> BTreeMap<String, BdIfPort> {
    let mut out = BTreeMap::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (name, iv) in obj {
        let mode = iv.get("mode").and_then(|x| x.as_str()).unwrap_or("Slave").to_string();
        let vlnv = iv
            .get("vlnv_bus_definition")
            .or_else(|| iv.get("vlnv"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let params = json_param_map(&iv["parameters"]);
        out.insert(name.clone(), BdIfPort { mode, vlnv, params });
    }
    out
}

fn parse_json_design_node(v: &serde_json::Value, name: String, top_segs: &[AddrSeg]) -> Result<BdDesign, String> {
    let ports = json_ports(&v["ports"]);
    let if_ports = json_if_ports(&v["interface_ports"]);

    let mut addr_segs = top_segs.to_vec();
    if let Some(addr_obj) = v.get("addressing").and_then(|x| x.as_object()) {
        for (master_path, mval) in addr_obj {
            if let Some(spaces) = mval.get("address_spaces").and_then(|x| x.as_object()) {
                for sp in spaces.values() {
                    if let Some(segs) = sp.get("segments").and_then(|x| x.as_object()) {
                        for seg in segs.values() {
                            let target = seg.get("address_block").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let offset = seg.get("offset").and_then(|x| x.as_str()).and_then(parse_num_u64).unwrap_or(0);
                            let range = seg.get("range").and_then(|x| x.as_str()).and_then(parse_num_u64).unwrap_or(65536);
                            addr_segs.push(AddrSeg {
                                _master: master_path.trim_start_matches('/').to_string(),
                                target,
                                offset,
                                range,
                            });
                        }
                    }
                }
            }
        }
    }

    let mut components = BTreeMap::new();
    if let Some(comps) = v.get("components").and_then(|x| x.as_object()) {
        for (cname, cval) in comps {
            let vlnv = cval.get("vlnv").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let xci_name = cval
                .get("xci_name")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{name}_{cname}_0"));
            let params = json_param_map(&cval["parameters"]);
            let cports = json_ports(&cval["ports"]);
            let cif_ports = json_if_ports(&cval["interface_ports"]);

            // Only descend into user hierarchical cells (no vlnv), keeping
            // Vivado IP wrappers like axi_interconnect opaque.
            let sub_design = if vlnv.is_empty() && cval.get("components").is_some() {
                Some(Box::new(parse_json_design_node(cval, xci_name.clone(), &addr_segs)?))
            } else {
                None
            };

            components.insert(
                cname.clone(),
                BdComp {
                    name: cname.clone(),
                    vlnv,
                    xci_name,
                    params,
                    ports: cports,
                    if_ports: cif_ports,
                    sub_design,
                },
            );
        }
    }

    let mut nets = Vec::new();
    if let Some(nmap) = v.get("nets").and_then(|x| x.as_object()) {
        for (nname, nval) in nmap {
            let mut nports = Vec::new();
            if let Some(arr) = nval.get("ports").and_then(|x| x.as_array()) {
                for p in arr {
                    if let Some(s) = p.as_str() {
                        nports.push(s.to_string());
                    }
                }
            }
            if !nports.is_empty() {
                nets.push(BdNet { name: nname.clone(), ports: nports });
            }
        }
    }

    let mut if_nets = Vec::new();
    if let Some(imap) = v.get("interface_nets").and_then(|x| x.as_object()) {
        for (iname, ival) in imap {
            let mut eps = Vec::new();
            if let Some(arr) = ival.get("interface_ports").and_then(|x| x.as_array()) {
                for p in arr {
                    if let Some(s) = p.as_str() {
                        eps.push(s.to_string());
                    }
                }
            }
            if !eps.is_empty() {
                if_nets.push(BdIfNet { name: iname.clone(), endpoints: eps });
            }
        }
    }

    Ok(BdDesign {
        name,
        ports,
        if_ports,
        components,
        nets,
        if_nets,
        addr_segs,
    })
}

fn parse_json_bd(text: &str, fallback_name: &str) -> Result<BdDesign, String> {
    let root: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON .bd: {e}"))?;
    let des = root.get("design").unwrap_or(&root);
    let name = des
        .get("design_info")
        .and_then(|d| d.get("name"))
        .and_then(|n| n.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    parse_json_design_node(des, name, &[])
}

// ---------------------------------------------------------------------------
// Legacy XML .bd Parser (Vivado 2014 - 2018.2)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct XmlNode {
    tag: String,
    attrs: HashMap<String, String>,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn find(&self, local_or_full: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.tag == local_or_full || c.local_tag() == local_or_full)
    }

    fn find_all(&self, local_or_full: &str) -> Vec<&XmlNode> {
        self.children
            .iter()
            .filter(|c| c.tag == local_or_full || c.local_tag() == local_or_full)
            .collect()
    }

    fn child_text(&self, local_or_full: &str) -> Option<&str> {
        self.find(local_or_full).map(|n| n.text.trim())
    }

    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .get(key)
            .or_else(|| {
                self.attrs
                    .iter()
                    .find(|(k, _)| k.rsplit(':').next() == Some(key))
                    .map(|(_, v)| v)
            })
            .map(String::as_str)
    }

    fn local_tag(&self) -> &str {
        self.tag.rsplit(':').next().unwrap_or(&self.tag)
    }
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn parse_xml_nodes(src: &str) -> Result<XmlNode, String> {
    let mut rest = src;
    let mut stack: Vec<XmlNode> = vec![XmlNode {
        tag: "__root__".into(),
        attrs: HashMap::new(),
        text: String::new(),
        children: Vec::new(),
    }];

    while let Some(lt) = rest.find('<') {
        let txt = &rest[..lt];
        if !txt.trim().is_empty() {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&unescape_xml(txt));
            }
        }
        rest = &rest[lt + 1..];
        if rest.starts_with('?') {
            let end = rest.find("?>").ok_or("unterminated XML PI")?;
            rest = &rest[end + 2..];
            continue;
        }
        if rest.starts_with("!--") {
            let end = rest.find("-->").ok_or("unterminated XML comment")?;
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with('/') {
            let end = rest.find('>').ok_or("unterminated XML close tag")?;
            rest = &rest[end + 1..];
            if stack.len() > 1 {
                let node = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(node);
            }
            continue;
        }
        // Opening or self-closing tag (respect quotes in attributes).
        let mut in_q: Option<char> = None;
        let mut end = None;
        for (i, ch) in rest.char_indices() {
            if let Some(q) = in_q {
                if ch == q {
                    in_q = None;
                }
            } else if ch == '"' || ch == '\'' {
                in_q = Some(ch);
            } else if ch == '>' {
                end = Some(i);
                break;
            }
        }
        let end = end.ok_or("unterminated XML start tag")?;
        let inside = rest[..end].trim();
        rest = &rest[end + 1..];
        let self_close = inside.ends_with('/');
        let inside = inside.strip_suffix('/').unwrap_or(inside).trim();
        let mut tag_end = inside.len();
        for (i, ch) in inside.char_indices() {
            if ch.is_whitespace() {
                tag_end = i;
                break;
            }
        }
        let tag = inside[..tag_end].to_string();
        let mut attrs = HashMap::new();
        let mut attr_s = inside[tag_end..].trim();
        while !attr_s.is_empty() {
            let Some(eq) = attr_s.find('=') else { break };
            let k = attr_s[..eq].trim().to_string();
            attr_s = attr_s[eq + 1..].trim_start();
            let q = attr_s.chars().next();
            if q == Some('"') || q == Some('\'') {
                let qc = q.unwrap();
                let after = &attr_s[1..];
                if let Some(qe) = after.find(qc) {
                    attrs.insert(k, unescape_xml(&after[..qe]));
                    attr_s = after[qe + 1..].trim_start();
                    continue;
                }
            }
            break;
        }
        let node = XmlNode {
            tag,
            attrs,
            text: String::new(),
            children: Vec::new(),
        };
        if self_close {
            stack.last_mut().unwrap().children.push(node);
        } else {
            stack.push(node);
        }
    }

    Ok(stack.into_iter().next().unwrap())
}

fn parse_xml_bd(text: &str, fallback_name: &str) -> Result<BdDesign, String> {
    let root = parse_xml_nodes(text)?;
    let repo = root.find("repository").unwrap_or(&root);
    let comp_node = repo.find("component").unwrap_or(repo);

    let name = repo
        .attr("top")
        .or_else(|| comp_node.child_text("name"))
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();

    let mut if_ports = BTreeMap::new();
    if let Some(bis) = comp_node.find("busInterfaces") {
        for bi in bis.find_all("busInterface") {
            let Some(bname) = bi.child_text("name") else { continue };
            let mode = if bi.find("master").is_some() {
                "Master".to_string()
            } else {
                "Slave".to_string()
            };
            let vlnv = bi
                .find("busType")
                .map(|bt| {
                    format!(
                        "{}:{}:{}:{}",
                        bt.attr("vendor").unwrap_or("xilinx.com"),
                        bt.attr("library").unwrap_or("interface"),
                        bt.attr("name").unwrap_or(""),
                        bt.attr("version").unwrap_or("1.0")
                    )
                })
                .unwrap_or_default();
            if_ports.insert(
                bname.to_string(),
                BdIfPort {
                    mode,
                    vlnv,
                    params: HashMap::new(),
                },
            );
        }
    }

    let mut ports = BTreeMap::new();
    if let Some(pnodes) = comp_node.find("model").and_then(|m| m.find("ports")) {
        for pn in pnodes.find_all("port") {
            let Some(pname) = pn.child_text("name") else { continue };
            let wire = pn.find("wire");
            let dir = match wire.and_then(|w| w.child_text("direction")).unwrap_or("in") {
                "out" => PortDir::Out,
                "inout" => PortDir::InOut,
                _ => PortDir::In,
            };
            let vec_n = wire.and_then(|w| w.find("vector"));
            let left = vec_n.and_then(|v| v.child_text("left")).and_then(|s| s.parse().ok());
            let right = vec_n.and_then(|v| v.child_text("right")).and_then(|s| s.parse().ok());
            ports.insert(pname.to_string(), BdPort::new(dir, left, right));
        }
    }

    let des_node = comp_node.find("design").or_else(|| repo.find("design")).unwrap_or(repo);

    let mut components = BTreeMap::new();
    if let Some(cis) = des_node.find("componentInstances") {
        for ci in cis.find_all("componentInstance") {
            let Some(inst_name) = ci.child_text("instanceName") else { continue };
            let vlnv = ci
                .find("componentRef")
                .map(|cr| {
                    format!(
                        "{}:{}:{}:{}",
                        cr.attr("vendor").unwrap_or("xilinx.com"),
                        cr.attr("library").unwrap_or("ip"),
                        cr.attr("name").unwrap_or(""),
                        cr.attr("version").unwrap_or("1.0")
                    )
                })
                .unwrap_or_default();
            let mut params = HashMap::new();
            let mut xci_name = format!("{name}_{inst_name}_0");
            if let Some(cevs) = ci.find("configurableElementValues") {
                for cev in cevs.find_all("configurableElementValue") {
                    if let Some(k) = cev.attr("referenceId") {
                        let val = cev.text.trim().to_string();
                        if k == "bd:xciName" && !val.is_empty() {
                            xci_name = val;
                        } else {
                            params.insert(k.to_string(), val);
                        }
                    }
                }
            }
            components.insert(
                inst_name.to_string(),
                BdComp {
                    name: inst_name.to_string(),
                    vlnv,
                    xci_name,
                    params,
                    ports: BTreeMap::new(),
                    if_ports: BTreeMap::new(),
                    sub_design: None,
                },
            );
        }
    }

    let mut if_nets = Vec::new();
    if let Some(ics) = des_node.find("interconnections") {
        for ic in ics.find_all("interconnection") {
            let iname = ic.child_text("name").unwrap_or("inet").to_string();
            let mut eps = Vec::new();
            for ai in ic.find_all("activeInterface") {
                if let (Some(c), Some(b)) = (ai.attr("componentRef"), ai.attr("busRef")) {
                    eps.push(format!("{c}/{b}"));
                }
            }
            if !eps.is_empty() {
                if_nets.push(BdIfNet { name: iname, endpoints: eps });
            }
        }
    }
    if let Some(hcs) = des_node.find("hierConnections") {
        for hc in hcs.find_all("hierConnection") {
            let ext_if = hc
                .attr("interfaceRef")
                .and_then(|r| r.split('/').next())
                .unwrap_or("ext_if");
            let mut eps = vec![ext_if.to_string()];
            for ai in hc.find_all("activeInterface") {
                if let (Some(c), Some(b)) = (ai.attr("componentRef"), ai.attr("busRef")) {
                    eps.push(format!("{c}/{b}"));
                }
            }
            if eps.len() > 1 {
                if_nets.push(BdIfNet {
                    name: format!("hier_{ext_if}"),
                    endpoints: eps,
                });
            }
        }
    }

    let mut nets = Vec::new();
    if let Some(ahs) = des_node.find("adHocConnections") {
        for ah in ahs.find_all("adHocConnection") {
            let nname = ah.child_text("name").unwrap_or("net").to_string();
            let mut nports = Vec::new();
            for ip in ah.find_all("internalPortReference") {
                if let (Some(c), Some(p)) = (ip.attr("componentRef"), ip.attr("portRef")) {
                    nports.push(format!("{c}/{p}"));
                }
            }
            for ep in ah.find_all("externalPortReference") {
                if let Some(p) = ep.attr("portRef") {
                    nports.push(p.to_string());
                }
            }
            if !nports.is_empty() {
                nets.push(BdNet { name: nname, ports: nports });
            }
        }
    }

    let mut addr_segs = Vec::new();
    if let Some(asps) = comp_node.find("addressSpaces") {
        for asp in asps.find_all("addressSpace") {
            if let Some(segs) = asp.find("segments") {
                for seg in segs.find_all("segment") {
                    let target = seg
                        .child_text("displayName")
                        .or_else(|| seg.child_text("name"))
                        .unwrap_or("")
                        .to_string();
                    let offset = seg.child_text("addressOffset").and_then(parse_num_u64).unwrap_or(0);
                    let range = seg.child_text("range").and_then(parse_num_u64).unwrap_or(65536);
                    addr_segs.push(AddrSeg {
                        _master: String::new(),
                        target,
                        offset,
                        range,
                    });
                }
            }
        }
    }

    Ok(BdDesign {
        name,
        ports,
        if_ports,
        components,
        nets,
        if_nets,
        addr_segs,
    })
}

// ---------------------------------------------------------------------------
// Bus definitions & Endpoint Port Mapping
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusKind {
    AxiMm,
    AxiS,
    Gpio,
    Uart,
    Bram,
    Ddr,
    FixedIo,
    Other,
}

fn classify_bus(vlnv: &str, name: &str) -> BusKind {
    let vl = vlnv.to_ascii_lowercase();
    let nl = name.to_ascii_uppercase();
    if vl.contains("aximm") || nl.contains("AXI") && !nl.contains("AXIS") {
        BusKind::AxiMm
    } else if vl.contains("axis") || nl.contains("AXIS") {
        BusKind::AxiS
    } else if vl.contains(":gpio:") || nl.starts_with("GPIO") || nl.contains("LED") || nl.contains("SWS") || nl.contains("BTN") {
        BusKind::Gpio
    } else if vl.contains(":uart:") || nl.contains("UART") {
        BusKind::Uart
    } else if vl.contains(":bram:") || nl.contains("BRAM") {
        BusKind::Bram
    } else if vl.contains(":ddrx:") || nl.starts_with("DDR") {
        BusKind::Ddr
    } else if vl.contains(":fixedio:") || nl.starts_with("FIXED_IO") {
        BusKind::FixedIo
    } else {
        BusKind::Other
    }
}

#[derive(Clone, Debug)]
struct BusSignalSpec {
    suffix: &'static str,
    width: u32,
}

#[derive(Clone, Debug)]
struct AxiIfCfg {
    data_w: u32,
    addr_w: u32,
    id_w: u32,
    len_w: u32,
    is_lite: bool,
    is_axi3: bool,
    prefix: String,
    upper: bool,
}

impl AxiIfCfg {
    fn pin(&self, base_lower: &str) -> String {
        let s = if self.upper {
            base_lower.to_ascii_uppercase()
        } else {
            base_lower.to_ascii_lowercase()
        };
        format!("{}_{}", self.prefix, s)
    }

    fn signals(&self) -> Vec<(&'static str, u32, bool)> {
        let mut s = vec![
            ("awvalid", 1, true),
            ("awready", 1, false),
            ("awaddr", self.addr_w, true),
            ("awprot", 3, true),
            ("wvalid", 1, true),
            ("wready", 1, false),
            ("wdata", self.data_w, true),
            ("wstrb", (self.data_w / 8).max(1), true),
            ("bvalid", 1, false),
            ("bready", 1, true),
            ("bresp", 2, false),
            ("arvalid", 1, true),
            ("arready", 1, false),
            ("araddr", self.addr_w, true),
            ("arprot", 3, true),
            ("rvalid", 1, false),
            ("rready", 1, true),
            ("rdata", self.data_w, false),
            ("rresp", 2, false),
        ];
        if !self.is_lite {
            s.extend([
                ("awlen", self.len_w, true),
                ("awsize", 3, true),
                ("awburst", 2, true),
                ("awlock", if self.is_axi3 { 2 } else { 1 }, true),
                ("awcache", 4, true),
                ("awqos", 4, true),
                ("wlast", 1, true),
                ("arlen", self.len_w, true),
                ("arsize", 3, true),
                ("arburst", 2, true),
                ("arlock", if self.is_axi3 { 2 } else { 1 }, true),
                ("arcache", 4, true),
                ("arqos", 4, true),
                ("rlast", 1, false),
            ]);
            if self.id_w > 0 {
                s.push(("awid", self.id_w, true));
                s.push(("bid", self.id_w, false));
                s.push(("arid", self.id_w, true));
                s.push(("rid", self.id_w, false));
                if self.is_axi3 {
                    s.push(("wid", self.id_w, true));
                }
            }
        }
        s
    }

    fn has_sig(&self, sig: &str) -> bool {
        self.signals().iter().any(|(s, _, _)| *s == sig)
    }
}

fn axi_cfg_for_endpoint(comp: &BdComp, if_name: &str) -> AxiIfCfg {
    let kind = comp.ip_kind();
    let up = if_name.to_ascii_uppercase();
    match kind {
        "processing_system7" => {
            if up.starts_with("M_AXI_GP") {
                AxiIfCfg {
                    data_w: 32,
                    addr_w: 32,
                    id_w: 12,
                    len_w: 4,
                    is_lite: false,
                    is_axi3: true,
                    prefix: up,
                    upper: true,
                }
            } else {
                let hp_idx = up.chars().last().unwrap_or('0');
                let dw = comp.param_u64(&format!("PCW_S_AXI_HP{hp_idx}_DATA_WIDTH"), 64) as u32;
                AxiIfCfg {
                    data_w: dw.max(32),
                    addr_w: 32,
                    id_w: 6,
                    len_w: 4,
                    is_lite: false,
                    is_axi3: true,
                    prefix: up,
                    upper: true,
                }
            }
        }
        "axi_interconnect" | "smartconnect" => {
            let ip = comp.if_ports.get(if_name);
            let proto = ip
                .and_then(|p| p.params.get("PROTOCOL"))
                .map(|s| s.to_ascii_uppercase())
                .unwrap_or_default();
            let is_lite = proto == "AXI4LITE";
            let is_axi3 = proto == "AXI3";
            let id_w = ip.and_then(|p| p.params.get("ID_WIDTH")).and_then(|s| s.parse().ok()).unwrap_or(if is_lite { 0 } else { 12 });
            let dw = ip.and_then(|p| p.params.get("DATA_WIDTH")).and_then(|s| s.parse().ok()).unwrap_or(32);
            let aw = ip.and_then(|p| p.params.get("ADDR_WIDTH")).and_then(|s| s.parse().ok()).unwrap_or(32);
            AxiIfCfg {
                data_w: dw,
                addr_w: aw,
                id_w,
                len_w: if is_axi3 { 4 } else { 8 },
                is_lite,
                is_axi3,
                prefix: if_name.to_string(),
                upper: false,
            }
        }
        "axi_gpio" => AxiIfCfg {
            data_w: 32,
            addr_w: 9,
            id_w: 0,
            len_w: 8,
            is_lite: true,
            is_axi3: false,
            prefix: if_name.to_ascii_lowercase(),
            upper: false,
        },
        "axi_uartlite" => AxiIfCfg {
            data_w: 32,
            addr_w: 4,
            id_w: 0,
            len_w: 8,
            is_lite: true,
            is_axi3: false,
            prefix: if_name.to_ascii_lowercase(),
            upper: false,
        },
        "axi_timer" => AxiIfCfg {
            data_w: 32,
            addr_w: 5,
            id_w: 0,
            len_w: 8,
            is_lite: true,
            is_axi3: false,
            prefix: if_name.to_ascii_lowercase(),
            upper: false,
        },
        "axi_dynclk" => AxiIfCfg {
            data_w: comp.param_u64("C_S00_AXI_DATA_WIDTH", 32) as u32,
            addr_w: comp.param_u64("C_S00_AXI_ADDR_WIDTH", 5) as u32,
            id_w: 0,
            len_w: 8,
            is_lite: true,
            is_axi3: false,
            prefix: if_name.to_ascii_lowercase(),
            upper: false,
        },
        "axi_bram_ctrl" => {
            let is_lite = comp
                .param_str("PROTOCOL")
                .or_else(|| comp.param_str("C_S_AXI_PROTOCOL"))
                .is_some_and(|s| s.eq_ignore_ascii_case("AXI4LITE"));
            AxiIfCfg {
                data_w: comp.param_u64("DATA_WIDTH", comp.param_u64("C_S_AXI_DATA_WIDTH", 32)) as u32,
                addr_w: comp.param_u64("C_S_AXI_ADDR_WIDTH", 16) as u32,
                id_w: if is_lite { 0 } else { comp.param_u64("ID_WIDTH", 1) as u32 },
                len_w: 8,
                is_lite,
                is_axi3: false,
                prefix: if_name.to_ascii_lowercase(),
                upper: false,
            }
        }
        "axi_dma" => {
            if up == "S_AXI_LITE" {
                AxiIfCfg {
                    data_w: 32,
                    addr_w: 10,
                    id_w: 0,
                    len_w: 8,
                    is_lite: true,
                    is_axi3: false,
                    prefix: "s_axi_lite".into(),
                    upper: false,
                }
            } else {
                let is_s2mm = up.contains("S2MM");
                let dw = if is_s2mm {
                    comp.param_u64("c_m_axi_s2mm_data_width", 32)
                } else {
                    comp.param_u64("c_m_axi_mm2s_data_width", 32)
                } as u32;
                AxiIfCfg {
                    data_w: dw,
                    addr_w: 32,
                    id_w: 1,
                    len_w: 8,
                    is_lite: false,
                    is_axi3: false,
                    prefix: if_name.to_ascii_lowercase(),
                    upper: false,
                }
            }
        }
        _ => AxiIfCfg {
            data_w: 32,
            addr_w: 32,
            id_w: 0,
            len_w: 8,
            is_lite: true,
            is_axi3: false,
            prefix: if_name.to_ascii_lowercase(),
            upper: false,
        },
    }
}

fn resolve_axi_port_cfg(parent: &BdDesign, comp: &BdComp, if_name: &str) -> AxiIfCfg {
    let mut cfg = axi_cfg_for_endpoint(comp, if_name);
    if !matches!(comp.ip_kind(), "axi_interconnect" | "smartconnect") {
        return cfg;
    }
    let self_ep = format!("{}/{}", comp.name, if_name);
    let peer = parent
        .if_nets
        .iter()
        .filter(|n| n.endpoints.iter().any(|e| e == &self_ep))
        .flat_map(|n| n.endpoints.iter())
        .filter(|e| *e != &self_ep)
        .find_map(|e| e.split_once('/'))
        .and_then(|(pc, pf)| parent.components.get(pc).map(|c| axi_cfg_for_endpoint(c, pf)));
    let Some(peer) = peer else { return cfg };
    let ip = comp.if_ports.get(if_name);
    let has_proto = ip.is_some_and(|p| p.params.contains_key("PROTOCOL"));
    let has_id = ip.is_some_and(|p| p.params.contains_key("ID_WIDTH"));
    let has_dw = ip.is_some_and(|p| p.params.contains_key("DATA_WIDTH"));
    let has_aw = ip.is_some_and(|p| p.params.contains_key("ADDR_WIDTH"));
    if !has_proto {
        cfg.is_lite = peer.is_lite;
        cfg.is_axi3 = peer.is_axi3;
        cfg.len_w = peer.len_w;
        if !has_id {
            cfg.id_w = peer.id_w;
        }
    }
    if !has_dw {
        cfg.data_w = peer.data_w;
    }
    if !has_aw {
        cfg.addr_w = peer.addr_w;
    }
    cfg
}

fn ddr_signals() -> Vec<BusSignalSpec> {
    vec![
        BusSignalSpec { suffix: "addr", width: 15 },
        BusSignalSpec { suffix: "ba", width: 3 },
        BusSignalSpec { suffix: "cas_n", width: 1 },
        BusSignalSpec { suffix: "ck_n", width: 1 },
        BusSignalSpec { suffix: "ck_p", width: 1 },
        BusSignalSpec { suffix: "cke", width: 1 },
        BusSignalSpec { suffix: "cs_n", width: 1 },
        BusSignalSpec { suffix: "dm", width: 4 },
        BusSignalSpec { suffix: "dq", width: 32 },
        BusSignalSpec { suffix: "dqs_n", width: 4 },
        BusSignalSpec { suffix: "dqs_p", width: 4 },
        BusSignalSpec { suffix: "odt", width: 1 },
        BusSignalSpec { suffix: "ras_n", width: 1 },
        BusSignalSpec { suffix: "reset_n", width: 1 },
        BusSignalSpec { suffix: "we_n", width: 1 },
    ]
}

fn fixed_io_signals() -> Vec<BusSignalSpec> {
    vec![
        BusSignalSpec { suffix: "ddr_vrn", width: 1 },
        BusSignalSpec { suffix: "ddr_vrp", width: 1 },
        BusSignalSpec { suffix: "mio", width: 54 },
        BusSignalSpec { suffix: "ps_clk", width: 1 },
        BusSignalSpec { suffix: "ps_porb", width: 1 },
        BusSignalSpec { suffix: "ps_srstb", width: 1 },
    ]
}

// ---------------------------------------------------------------------------
// Module & Hierarchy Emission
// ---------------------------------------------------------------------------

fn emit_bd_hierarchy(
    d: &BdDesign,
    part: Option<&str>,
    emitted_mods: &mut HashSet<String>,
    components_out: &mut Vec<String>,
    notes: &mut Vec<String>,
    sv: &mut String,
) -> Result<BTreeMap<String, BdPort>, String> {
    // 1. Emit nested hierarchical blocks + component IP modules first.
    let mut comp_mod_names: BTreeMap<String, String> = BTreeMap::new();
    let mut comp_port_dirs: BTreeMap<String, BTreeMap<String, BdPort>> = BTreeMap::new();

    for (cname, comp) in &d.components {
        if let Some(sub) = &comp.sub_design {
            emit_bd_hierarchy(sub, part, emitted_mods, components_out, notes, sv)?;
            comp_mod_names.insert(cname.clone(), sub.name.clone());
            comp_port_dirs.insert(cname.clone(), sub.ports.clone());
            continue;
        }
        if let Some(ref_mod) = comp.module_ref_name() {
            comp_mod_names.insert(cname.clone(), ref_mod.to_string());
            comp_port_dirs.insert(cname.clone(), comp.ports.clone());
            continue;
        }
        let mod_name = comp.xci_name.clone();
        comp_mod_names.insert(cname.clone(), mod_name.clone());
        if !emitted_mods.contains(&mod_name) {
            emitted_mods.insert(mod_name.clone());
            let (mod_sv, ports_map, note) = emit_ip_component(comp, d, &mod_name, part)?;
            sv.push_str(&mod_sv);
            sv.push('\n');
            components_out.push(mod_name.clone());
            if !note.is_empty() {
                notes.push(note);
            }
            comp_port_dirs.insert(cname.clone(), ports_map);
        } else {
            let (_, ports_map, _) = emit_ip_component(comp, d, &mod_name, part)?;
            comp_port_dirs.insert(cname.clone(), ports_map);
        }
    }

    // 2. Build port list and internal connections for `d`.
    let mut top_ports: BTreeMap<String, BdPort> = d.ports.clone();
    let mut net_wires: BTreeMap<String, u32> = BTreeMap::new();
    let mut pin_conns: HashMap<(String, String), String> = HashMap::new();
    let mut top_assigns: Vec<String> = Vec::new();
    let mut extra_wires: Vec<(String, u32)> = Vec::new();

    // Determine width of each scalar/vector net from connected ports.
    for net in &d.nets {
        let mut w = 1u32;
        for ep in &net.ports {
            if let Some((c, p)) = ep.split_once('/') {
                if let Some(bp) = comp_port_dirs.get(c).and_then(|m| find_port_ci(m, p)) {
                    w = w.max(bp.width());
                }
            } else if let Some(tp) = top_ports.get(ep) {
                w = w.max(tp.width());
            }
        }
        let safe_net = sanitize_ident(&net.name);
        // If net has an external port directly, alias or connect through assign/wire.
        let ext: Vec<&str> = net.ports.iter().filter(|e| !e.contains('/')).map(String::as_str).collect();
        if ext.len() == 1 {
            let tp_name = ext[0];
            for ep in &net.ports {
                if let Some((c, p)) = ep.split_once('/') {
                    pin_conns.insert((c.to_string(), p.to_string()), tp_name.to_string());
                }
            }
        } else {
            net_wires.insert(safe_net.clone(), w);
            for ep in &net.ports {
                if let Some((c, p)) = ep.split_once('/') {
                    pin_conns.insert((c.to_string(), p.to_string()), safe_net.clone());
                } else if let Some(tp) = top_ports.get(ep) {
                    match tp.dir {
                        PortDir::In => top_assigns.push(format!("  assign {safe_net} = {ep};")),
                        PortDir::Out | PortDir::InOut => top_assigns.push(format!("  assign {ep} = {safe_net};")),
                    }
                }
            }
        }
    }

    // 3. Expand interface nets into wires + external ports.
    for inet in &d.if_nets {
        let mut comp_eps: Vec<(&BdComp, &str)> = Vec::new();
        let mut ext_eps: Vec<&str> = Vec::new();
        for ep in &inet.endpoints {
            if let Some((c, ifn)) = ep.split_once('/') {
                if let Some(comp) = d.components.get(c) {
                    comp_eps.push((comp, ifn));
                }
            } else {
                ext_eps.push(ep.as_str());
            }
        }

        let ext_vlnv = ext_eps
            .first()
            .and_then(|e| d.if_ports.get(*e))
            .map(|p| p.vlnv.as_str())
            .unwrap_or("");
        let comp_vlnv = comp_eps
            .first()
            .and_then(|(c, ifn)| c.if_ports.get(*ifn))
            .map(|p| p.vlnv.as_str())
            .unwrap_or(ext_vlnv);
        let first_if = ext_eps
            .first()
            .copied()
            .or_else(|| comp_eps.first().map(|(_, f)| *f))
            .unwrap_or(&inet.name);
        let kind = classify_bus(comp_vlnv, first_if);
        let safe_inet = sanitize_ident(&inet.name);

        match kind {
            BusKind::Ddr | BusKind::FixedIo => {
                let sigs = if kind == BusKind::Ddr { ddr_signals() } else { fixed_io_signals() };
                for ext in &ext_eps {
                    for s in &sigs {
                        let pname = format!("{ext}_{}", s.suffix);
                        top_ports.entry(pname).or_insert(BdPort {
                            dir: PortDir::InOut,
                            left: (s.width > 1).then_some(s.width as i32 - 1),
                            right: (s.width > 1).then_some(0),
                            ps7_dedicated: true,
                        });
                    }
                }
            }
            BusKind::Gpio => {
                let gpio_comp = comp_eps.iter().find(|(c, _)| c.ip_kind() == "axi_gpio");
                let is_ch2 = comp_eps.iter().any(|(_, f)| f.eq_ignore_ascii_case("GPIO2"));
                let w = gpio_comp
                    .map(|(c, _)| {
                        if is_ch2 {
                            c.param_u64("C_GPIO2_WIDTH", c.param_u64("C_GPIO_WIDTH", 32))
                        } else {
                            c.param_u64("C_GPIO_WIDTH", 32)
                        }
                    })
                    .unwrap_or(32) as u32;
                let all_out = gpio_comp.is_some_and(|(c, _)| {
                    c.param_bool(if is_ch2 { "C_ALL_OUTPUTS_2" } else { "C_ALL_OUTPUTS" }, false)
                });
                let all_in = gpio_comp.is_some_and(|(c, _)| {
                    c.param_bool(if is_ch2 { "C_ALL_INPUTS_2" } else { "C_ALL_INPUTS" }, false)
                });
                let pfx = comp_eps.first().map(|(_, f)| f.to_ascii_lowercase()).unwrap_or_else(|| "gpio".into());
                let tri_i = format!("{safe_inet}_tri_i");
                let tri_o = format!("{safe_inet}_tri_o");
                let tri_t = format!("{safe_inet}_tri_t");
                if let Some(ext) = ext_eps.first() {
                    if all_out {
                        let op = format!("{ext}_tri_o");
                        top_ports.entry(op.clone()).or_insert(BdPort::sized(PortDir::Out, w));
                        extra_wires.push((tri_i.clone(), w));
                        extra_wires.push((tri_t.clone(), w));
                        for (c, _) in &comp_eps {
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_o")), op.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_i")), tri_i.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_t")), tri_t.clone());
                        }
                        top_assigns.push(format!("  assign {tri_i} = {op};"));
                    } else if all_in {
                        let ip = format!("{ext}_tri_i");
                        top_ports.entry(ip.clone()).or_insert(BdPort::sized(PortDir::In, w));
                        extra_wires.push((tri_o.clone(), w));
                        extra_wires.push((tri_t.clone(), w));
                        for (c, _) in &comp_eps {
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_i")), ip.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_o")), tri_o.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_t")), tri_t.clone());
                        }
                    } else {
                        let iop = format!("{ext}_tri_io");
                        top_ports.entry(iop.clone()).or_insert(BdPort::sized(PortDir::InOut, w));
                        extra_wires.push((tri_i.clone(), w));
                        extra_wires.push((tri_o.clone(), w));
                        extra_wires.push((tri_t.clone(), w));
                        for (c, _) in &comp_eps {
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_i")), tri_i.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_o")), tri_o.clone());
                            pin_conns.insert((c.name.clone(), format!("{pfx}_io_t")), tri_t.clone());
                        }
                        if w == 1 {
                            top_assigns.push(format!("  assign {iop} = {tri_t} ? 1'bz : {tri_o};"));
                            top_assigns.push(format!("  assign {tri_i} = {iop};"));
                        } else {
                            for b in 0..w {
                                top_assigns.push(format!("  assign {iop}[{b}] = {tri_t}[{b}] ? 1'bz : {tri_o}[{b}];"));
                            }
                            top_assigns.push(format!("  assign {tri_i} = {iop};"));
                        }
                    }
                }
            }
            BusKind::Uart => {
                let w_tx = format!("{safe_inet}_txd");
                let w_rx = format!("{safe_inet}_rxd");
                if let Some(ext) = ext_eps.first() {
                    let pt = format!("{ext}_txd");
                    let pr = format!("{ext}_rxd");
                    top_ports.entry(pt.clone()).or_insert(BdPort::sized(PortDir::Out, 1));
                    top_ports.entry(pr.clone()).or_insert(BdPort::sized(PortDir::In, 1));
                    for (c, _) in &comp_eps {
                        pin_conns.insert((c.name.clone(), "tx".into()), pt.clone());
                        pin_conns.insert((c.name.clone(), "rx".into()), pr.clone());
                    }
                } else {
                    extra_wires.push((w_tx.clone(), 1));
                    extra_wires.push((w_rx.clone(), 1));
                    for (c, _) in &comp_eps {
                        pin_conns.insert((c.name.clone(), "tx".into()), w_tx.clone());
                        pin_conns.insert((c.name.clone(), "rx".into()), w_rx.clone());
                    }
                }
            }
            BusKind::Bram => {
                let is_b = comp_eps.iter().any(|(_, f)| f.ends_with('B') || f.ends_with('b'));
                let suf = if is_b { "b" } else { "a" };
                let dw = comp_eps
                    .iter()
                    .map(|(c, _)| c.param_u64("DATA_WIDTH", c.param_u64("C_S_AXI_DATA_WIDTH", c.param_u64("C_WRITE_WIDTH_A", c.param_u64("Write_Width_A", 32)))))
                    .max()
                    .unwrap_or(32) as u32;
                let aw = comp_eps
                    .iter()
                    .map(|(c, _)| c.param_u64("C_S_AXI_ADDR_WIDTH", 16))
                    .max()
                    .unwrap_or(16) as u32;
                let has_ctrl = comp_eps.iter().any(|(c, _)| c.ip_kind() == "axi_bram_ctrl");
                let word_lsb = if has_ctrl { (dw / 8).max(1).trailing_zeros() } else { 0 };
                let bspecs = [
                    ("rst", 1, true),
                    ("clk", 1, true),
                    ("en", 1, true),
                    ("we", (dw / 8).max(1), true),
                    ("addr", aw, true),
                    ("wrdata", dw, true),
                    ("rddata", dw, false),
                ];
                let bmg_pin = |sig: &str| match sig {
                    "wrdata" => format!("din{suf}"),
                    "rddata" => format!("dout{suf}"),
                    _ => format!("{sig}{suf}"),
                };
                for (sig, w, m_out) in bspecs {
                    let wn = format!("{safe_inet}_{sig}");
                    if let Some(ext) = ext_eps.first() {
                        let pname = format!("{ext}_{sig}");
                        top_ports.entry(pname.clone()).or_insert(BdPort::sized(if m_out { PortDir::Out } else { PortDir::In }, w));
                        for (c, _) in &comp_eps {
                            let is_bmg = c.ip_kind() == "blk_mem_gen";
                            let pin = if is_bmg { bmg_pin(sig) } else { format!("bram_{sig}_{suf}") };
                            let expr = if is_bmg && sig == "addr" && word_lsb > 0 && w > word_lsb {
                                format!("{pname}[{}:{}]", w - 1, word_lsb)
                            } else {
                                pname.clone()
                            };
                            pin_conns.insert((c.name.clone(), pin), expr);
                        }
                    } else {
                        extra_wires.push((wn.clone(), w));
                        for (c, _) in &comp_eps {
                            let is_bmg = c.ip_kind() == "blk_mem_gen";
                            let pin = if is_bmg { bmg_pin(sig) } else { format!("bram_{sig}_{suf}") };
                            let expr = if is_bmg && sig == "addr" && word_lsb > 0 && w > word_lsb {
                                format!("{wn}[{}:{}]", w - 1, word_lsb)
                            } else {
                                wn.clone()
                            };
                            pin_conns.insert((c.name.clone(), pin), expr);
                        }
                    }
                }
            }
            BusKind::AxiS => {
                let tw = comp_eps
                    .iter()
                    .flat_map(|(c, _)| {
                        [
                            c.param_u64("C_M_AXIS_TDATA_WIDTH", 0),
                            c.param_u64("C_S_AXIS_TDATA_WIDTH", 0),
                            c.param_u64("C_M_DATA_TDATA_WIDTH", 0),
                            c.param_u64("C_DATA_WIDTH", 0),
                            c.param_u64("TDATA_NUM_BYTES", 0) * 8,
                        ]
                    })
                    .max()
                    .filter(|&w| w > 0)
                    .unwrap_or(32) as u32;
                for (sig, w) in [("tvalid", 1u32), ("tready", 1), ("tdata", tw), ("tlast", 1), ("tkeep", (tw / 8).max(1))] {
                    let wn = format!("{safe_inet}_{sig}");
                    extra_wires.push((wn.clone(), w));
                    for (c, f) in &comp_eps {
                        let pfx = f.to_ascii_lowercase();
                        pin_conns.insert((c.name.clone(), format!("{pfx}_{sig}")), wn.clone());
                    }
                }
            }
            BusKind::AxiMm => {
                // Negotiate shared AXI bus widths across endpoints, preferring interconnect/master config.
                let cfgs: Vec<(&BdComp, &str, AxiIfCfg)> = comp_eps
                    .iter()
                    .map(|(c, f)| (*c, *f, resolve_axi_port_cfg(d, c, f)))
                    .collect();
                let master_cfg = cfgs
                    .iter()
                    .find(|(c, f, _)| {
                        c.if_ports.get(*f).is_some_and(|p| p.mode == "Master")
                            || f.to_ascii_uppercase().starts_with("M")
                    })
                    .or_else(|| cfgs.first())
                    .map(|(_, _, g)| g.clone())
                    .unwrap_or(AxiIfCfg {
                        data_w: 32,
                        addr_w: 32,
                        id_w: 0,
                        len_w: 8,
                        is_lite: true,
                        is_axi3: false,
                        prefix: "axi".into(),
                        upper: false,
                    });
                let max_dw = cfgs.iter().map(|(_, _, g)| g.data_w).max().unwrap_or(32);
                let max_aw = cfgs.iter().map(|(_, _, g)| g.addr_w).max().unwrap_or(32);
                let max_id = cfgs.iter().map(|(_, _, g)| g.id_w).max().unwrap_or(0);
                let any_full = cfgs.iter().any(|(_, _, g)| !g.is_lite);
                let any_axi3 = cfgs.iter().any(|(_, _, g)| g.is_axi3);
                let bus = AxiIfCfg {
                    data_w: max_dw,
                    addr_w: max_aw,
                    id_w: max_id,
                    len_w: if any_axi3 && cfgs.iter().all(|(_, _, g)| g.is_axi3 || g.is_lite) { 4 } else { 8 },
                    is_lite: !any_full,
                    is_axi3: any_axi3,
                    prefix: master_cfg.prefix.clone(),
                    upper: false,
                };
                let has_slave_driver = |sig: &str| {
                    cfgs.iter().any(|(c, f, g)| {
                        let is_m = c.if_ports.get(*f).is_some_and(|p| p.mode == "Master")
                            || f.to_ascii_uppercase().starts_with("M");
                        !is_m && g.has_sig(sig)
                    })
                };
                for (sig, w, m_out) in bus.signals() {
                    let wn = format!("{safe_inet}_{sig}");
                    if let Some(ext) = ext_eps.first() {
                        let pname = format!("{ext}_{sig}");
                        let is_ext_m = d.if_ports.get(*ext).is_some_and(|p| p.mode == "Master");
                        let dir = if is_ext_m ^ !m_out { PortDir::Out } else { PortDir::In };
                        top_ports.entry(pname.clone()).or_insert(BdPort::sized(dir, w));
                        for (c, _, cfg) in &cfgs {
                            if cfg.has_sig(sig) {
                                pin_conns.insert((c.name.clone(), cfg.pin(sig)), pname.clone());
                            }
                        }
                    } else {
                        extra_wires.push((wn.clone(), w));
                        for (c, _, cfg) in &cfgs {
                            if cfg.has_sig(sig) {
                                pin_conns.insert((c.name.clone(), cfg.pin(sig)), wn.clone());
                            }
                        }
                        if !m_out && !has_slave_driver(sig) {
                            let val = if sig == "rlast" { "1'b1".to_string() } else { format!("{w}'d0") };
                            top_assigns.push(format!("  assign {wn} = {val};"));
                        }
                    }
                }
            }
            BusKind::Other => {}
        }
    }

    // 4. Write top module `<d.name>` header, wires, assigns, instances.
    let port_decls: Vec<String> = top_ports.iter().map(|(n, p)| p.decl(n)).collect();
    let _ = writeln!(sv, "module {} (\n  {}\n);", d.name, port_decls.join(",\n  "));
    for (wn, w) in &net_wires {
        if *w > 1 {
            let _ = writeln!(sv, "  wire [{}:0] {wn};", w - 1);
        } else {
            let _ = writeln!(sv, "  wire {wn};");
        }
    }
    let mut emitted_wires: HashSet<String> = net_wires.keys().cloned().collect();
    for (wn, w) in &extra_wires {
        if emitted_wires.insert(wn.clone()) {
            if *w > 1 {
                let _ = writeln!(sv, "  wire [{}:0] {wn};", w - 1);
            } else {
                let _ = writeln!(sv, "  wire {wn};");
            }
        }
    }
    for a in &top_assigns {
        let _ = writeln!(sv, "{a}");
    }

    for (cname, comp) in &d.components {
        let mod_name = &comp_mod_names[cname];
        let pmap = &comp_port_dirs[cname];
        let mut conns = Vec::new();
        // Connect known ports; leave unmatched outputs open, tie unmatched scalar/vector inputs to 0.
        if !pmap.is_empty() {
            for (pname, bp) in pmap {
                if let Some(net) = find_conn_ci(&pin_conns, cname, pname) {
                    conns.push(format!(".{pname}({net})"));
                } else if bp.dir == PortDir::In {
                    conns.push(format!(".{pname}({}'d0)", bp.width()));
                } else if bp.dir == PortDir::Out {
                    conns.push(format!(".{pname}()"));
                }
            }
        } else {
            // module_ref without explicit component.ports dictionary: connect discovered pin_conns!
            let mut seen = BTreeSet::new();
            for ((c, p), net) in &pin_conns {
                if c == cname && seen.insert(p.clone()) {
                    conns.push(format!(".{p}({net})"));
                }
            }
        }
        let _ = writeln!(sv, "  {mod_name} {cname} ({});", conns.join(", "));
    }
    let _ = writeln!(sv, "endmodule");
    Ok(top_ports)
}

fn sanitize_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if i == 0 && ch.is_ascii_digit() {
                out.push('n');
            }
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "n_wire".into()
    } else {
        out
    }
}

fn find_port_ci<'a>(m: &'a BTreeMap<String, BdPort>, name: &str) -> Option<&'a BdPort> {
    m.get(name).or_else(|| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
}

fn find_conn_ci<'a>(m: &'a HashMap<(String, String), String>, comp: &str, pin: &str) -> Option<&'a str> {
    m.get(&(comp.to_string(), pin.to_string()))
        .or_else(|| {
            m.iter()
                .find(|((c, p), _)| c == comp && p.eq_ignore_ascii_case(pin))
                .map(|(_, v)| v)
        })
        .map(String::as_str)
}

// ---------------------------------------------------------------------------
// IP Component Codegen
// ---------------------------------------------------------------------------

fn emit_ip_component(
    comp: &BdComp,
    parent: &BdDesign,
    mod_name: &str,
    part: Option<&str>,
) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let kind = comp.ip_kind();
    // 1. Check if crate::ip builds it natively.
    if matches!(
        kind,
        "clk_wiz"
            | "axi_dynclk"
            | "blk_mem_gen"
            | "fifo_generator"
            | "dds_compiler"
            | "fir_compiler"
            | "xfft"
            | "floating_point"
            | "cordic"
            | "c_addsub"
            | "mult_gen"
            | "c_counter_binary"
            | "ila"
            | "vio"
            | "xlconstant"
            | "xlconcat"
            | "xlslice"
    ) {
        if let Some(ip) = build_delegated_ip(kind, mod_name, comp, part)? {
            let mut ports = BTreeMap::new();
            parse_sv_module_ports(&ip.sv, &mut ports);
            return Ok((ip.sv, ports, ip.note));
        }
    }

    match kind {
        "processing_system7" => emit_ps7_wrapper(comp, parent, mod_name),
        "proc_sys_reset" => emit_proc_sys_reset(comp, mod_name),
        "axi_interconnect" | "smartconnect" => emit_axi_interconnect(comp, parent, mod_name),
        "axi_gpio" => emit_axi_gpio(comp, mod_name),
        "axi_uartlite" => emit_axi_uartlite(comp, mod_name),
        "axi_bram_ctrl" => emit_axi_bram_ctrl(comp, mod_name),
        "axi_timer" => emit_axi_timer(comp, mod_name),
        "axi_dma" => emit_axi_dma(comp, mod_name),
        "util_vector_logic" => emit_util_vector_logic(comp, mod_name),
        "util_reduced_logic" => emit_util_reduced_logic(comp, mod_name),
        _ => emit_stub_component(comp, mod_name),
    }
}

fn build_delegated_ip(
    kind: &str,
    mod_name: &str,
    comp: &BdComp,
    part: Option<&str>,
) -> Result<Option<crate::ip::Ip>, String> {
    let mut params = comp.params.clone();
    if kind == "blk_mem_gen" {
        params.entry("C_INTERFACE_TYPE".into()).or_insert_with(|| "0".into());
        let mt = match params.get("Memory_Type").map(|s| s.as_str()) {
            Some("Simple_Dual_Port_RAM") => "1",
            Some("True_Dual_Port_RAM") => "2",
            Some("Single_Port_ROM") => "3",
            Some("Dual_Port_ROM") => "4",
            _ => "0",
        };
        params.entry("C_MEM_TYPE".into()).or_insert_with(|| mt.into());
        let w = comp.param_u64("Write_Width_A", comp.param_u64("C_WRITE_WIDTH_A", 32));
        let d = comp.param_u64("Write_Depth_A", comp.param_u64("C_WRITE_DEPTH_A", 1024)).max(2);
        let aw = d.next_power_of_two().trailing_zeros().max(1);
        for k in ["C_WRITE_WIDTH_A", "C_READ_WIDTH_A", "C_WRITE_WIDTH_B", "C_READ_WIDTH_B"] {
            params.entry(k.into()).or_insert_with(|| w.to_string());
        }
        for k in ["C_WRITE_DEPTH_A", "C_READ_DEPTH_A"] {
            params.entry(k.into()).or_insert_with(|| d.to_string());
        }
        for k in ["C_ADDRA_WIDTH", "C_ADDRB_WIDTH"] {
            params.entry(k.into()).or_insert_with(|| aw.to_string());
        }
        params.entry("C_HAS_ENA".into()).or_insert_with(|| "1".into());
        params.entry("C_HAS_ENB".into()).or_insert_with(|| "1".into());
        let wea = (w / 8).max(1);
        if wea > 1 {
            params.entry("C_USE_BYTE_WEA".into()).or_insert_with(|| "1".into());
            params.entry("C_WEA_WIDTH".into()).or_insert_with(|| wea.to_string());
        } else {
            params.entry("C_WEA_WIDTH".into()).or_insert_with(|| "1".into());
        }
        params.entry("C_WEB_WIDTH".into()).or_insert_with(|| wea.to_string());
        for k in [
            "C_HAS_MEM_OUTPUT_REGS_A",
            "C_HAS_MEM_OUTPUT_REGS_B",
            "C_HAS_MUX_OUTPUT_REGS_A",
            "C_HAS_MUX_OUTPUT_REGS_B",
        ] {
            params.entry(k.into()).or_insert_with(|| "0".into());
        }
        params.entry("C_WRITE_MODE_A".into()).or_insert_with(|| "WRITE_FIRST".into());
        params.entry("C_WRITE_MODE_B".into()).or_insert_with(|| "WRITE_FIRST".into());
    }
    match crate::ip::from_kind_params(kind, mod_name, &params, &params, &format!("{mod_name}.bd"), part) {
        Ok(ip) => Ok(Some(ip)),
        Err(e) if e.contains("not built by Helion yet") => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_sv_module_ports(sv: &str, out: &mut BTreeMap<String, BdPort>) {
    let Some(open) = sv.find('(') else { return };
    let Some(close) = sv[open + 1..].find(");") else { return };
    for decl in sv[open + 1..open + 1 + close].split(',') {
        let toks: Vec<&str> = decl.split_whitespace().collect();
        if toks.is_empty() {
            continue;
        }
        let dir = match toks[0] {
            "output" => PortDir::Out,
            "inout" => PortDir::InOut,
            _ => PortDir::In,
        };
        let name = toks.last().copied().unwrap_or("").trim();
        let (mut left, mut right) = (None, None);
        for t in &toks {
            if let Some(br) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                if let Some((l, r)) = br.split_once(':') {
                    left = l.parse().ok();
                    right = r.parse().ok();
                }
            }
        }
        if !name.is_empty() {
            out.insert(name.to_string(), BdPort::new(dir, left, right));
        }
    }
}

fn emit_stub_component(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let ports = comp.ports.clone();
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} ({});\n", decls.join(", "));
    for (n, p) in &ports {
        if p.dir == PortDir::Out {
            let _ = writeln!(sv, "  assign {n} = {}'d0;", p.width());
        }
    }
    sv.push_str("endmodule\n");
    Ok((
        sv,
        ports,
        format!("IP '{}' ('{}') in block design is stubbed at zero", comp.vlnv, comp.name),
    ))
}

fn emit_ps7_wrapper(
    comp: &BdComp,
    parent: &BdDesign,
    mod_name: &str,
) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let mut ports = BTreeMap::new();
    let mut add_p = |n: String, dir: PortDir, w: u32| {
        ports.insert(
            n,
            BdPort::sized(dir, w),
        );
    };

    // Detect connected FCLKs, GP masters, HP slaves, EMIO GPIO, IRQ from nets/if_nets.
    let net_pins: HashSet<String> = parent
        .nets
        .iter()
        .flat_map(|n| n.ports.iter())
        .filter_map(|p| p.strip_prefix(&format!("{}/", comp.name)))
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let active_ifs: HashSet<String> = parent
        .if_nets
        .iter()
        .flat_map(|n| n.endpoints.iter())
        .filter_map(|p| p.strip_prefix(&format!("{}/", comp.name)))
        .map(|s| s.to_ascii_uppercase())
        .collect();

    for i in 0..4 {
        if comp.param_bool(&format!("PCW_EN_CLK{i}_PORT"), i == 0) || net_pins.contains(&format!("FCLK_CLK{i}")) {
            add_p(format!("FCLK_CLK{i}"), PortDir::Out, 1);
        }
        if comp.param_bool(&format!("PCW_EN_RST{i}_PORT"), i == 0) || net_pins.contains(&format!("FCLK_RESET{i}_N")) {
            add_p(format!("FCLK_RESET{i}_N"), PortDir::Out, 1);
        }
    }
    if net_pins.contains("IRQ_F2P") {
        let irqw = comp.ports.get("IRQ_F2P").map(BdPort::width).unwrap_or(1);
        add_p("IRQ_F2P".into(), PortDir::In, irqw);
    }
    let gpio_w = comp.param_u64("PCW_GPIO_EMIO_GPIO_IO", 64).clamp(1, 64) as u32;
    if net_pins.contains("GPIO_I") || net_pins.contains("GPIO_O") || net_pins.contains("GPIO_T") || active_ifs.contains("GPIO_0") {
        add_p("GPIO_I".into(), PortDir::In, gpio_w);
        add_p("GPIO_O".into(), PortDir::Out, gpio_w);
        add_p("GPIO_T".into(), PortDir::Out, gpio_w);
    }

    let mut axi_ps7_conns: Vec<String> = Vec::new();
    let mut extra_assigns: Vec<String> = Vec::new();

    // Active M_AXI_GP0 / M_AXI_GP1 interfaces
    for gp in 0..2 {
        let if_n = format!("M_AXI_GP{gp}");
        if !active_ifs.contains(&if_n) && !net_pins.contains(&format!("{if_n}_ACLK")) {
            continue;
        }
        let cfg = axi_cfg_for_endpoint(comp, &if_n);
        add_p(format!("{if_n}_ACLK"), PortDir::In, 1);
        add_p(format!("{if_n}_ARESETN"), PortDir::Out, 1);
        axi_ps7_conns.push(format!(".MAXIGP{gp}ACLK({if_n}_ACLK)"));
        axi_ps7_conns.push(format!(".MAXIGP{gp}ARESETN({if_n}_ARESETN)"));
        for (sig, w, m_out) in cfg.signals() {
            let p_bd = cfg.pin(sig);
            let p_ps7 = format!("MAXIGP{gp}{}", sig.to_ascii_uppercase());
            add_p(p_bd.clone(), if m_out { PortDir::Out } else { PortDir::In }, w);
            if sig == "awsize" || sig == "arsize" {
                let wn = format!("w_ps7_{p_ps7}");
                extra_assigns.push(format!("  wire [1:0] {wn};"));
                extra_assigns.push(format!("  assign {p_bd} = {{1'b0, {wn}}};"));
                axi_ps7_conns.push(format!(".{p_ps7}({wn})"));
            } else {
                axi_ps7_conns.push(format!(".{p_ps7}({p_bd})"));
            }
        }
    }

    // Active S_AXI_HP0..3 interfaces
    for hp in 0..4 {
        let if_n = format!("S_AXI_HP{hp}");
        if !active_ifs.contains(&if_n) && !net_pins.contains(&format!("{if_n}_ACLK")) {
            continue;
        }
        let cfg = axi_cfg_for_endpoint(comp, &if_n);
        add_p(format!("{if_n}_ACLK"), PortDir::In, 1);
        add_p(format!("{if_n}_ARESETN"), PortDir::Out, 1);
        axi_ps7_conns.push(format!(".SAXIHP{hp}ACLK({if_n}_ACLK)"));
        axi_ps7_conns.push(format!(".SAXIHP{hp}ARESETN({if_n}_ARESETN)"));
        for (sig, w, m_out) in cfg.signals() {
            let p_bd = cfg.pin(sig);
            let p_ps7 = format!("SAXIHP{hp}{}", sig.to_ascii_uppercase());
            add_p(p_bd.clone(), if m_out { PortDir::In } else { PortDir::Out }, w);
            if sig == "awsize" || sig == "arsize" {
                axi_ps7_conns.push(format!(".{p_ps7}({p_bd}[1:0])"));
            } else {
                axi_ps7_conns.push(format!(".{p_ps7}({p_bd})"));
            }
        }
    }

    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} (\n  {}\n);\n", decls.join(",\n  "));
    sv.push_str("  wire [3:0] ps7_fclk;\n  wire [3:0] ps7_frstn;\n");
    for a in &extra_assigns {
        sv.push_str(a);
        sv.push('\n');
    }
    for i in 0..4 {
        if ports.contains_key(&format!("FCLK_CLK{i}")) {
            let _ = writeln!(sv, "  assign FCLK_CLK{i} = ps7_fclk[{i}];");
        }
        if ports.contains_key(&format!("FCLK_RESET{i}_N")) {
            let _ = writeln!(sv, "  assign FCLK_RESET{i}_N = ps7_frstn[{i}];");
        }
    }
    let mut ps7_pins = vec![
        ".FCLKCLK(ps7_fclk)".to_string(),
        ".FCLKRESETN(ps7_frstn)".to_string(),
        ".EMIOUART0RX(1'b1)".to_string(),
        ".EMIOUART1RX(1'b1)".to_string(),
    ];
    if ports.contains_key("IRQ_F2P") {
        let irqw = ports["IRQ_F2P"].width();
        if irqw < 20 {
            ps7_pins.push(format!(".IRQF2P({{{}'d0, IRQ_F2P}})", 20 - irqw));
        } else {
            ps7_pins.push(".IRQF2P(IRQ_F2P[19:0])".into());
        }
    }
    if ports.contains_key("GPIO_I") {
        sv.push_str("  wire [63:0] ps7_gpio_o, ps7_gpio_tn;\n");
        let pad = 64 - gpio_w;
        if pad > 0 {
            ps7_pins.push(format!(".EMIOGPIOI({{{pad}'d0, GPIO_I}})"));
        } else {
            ps7_pins.push(".EMIOGPIOI(GPIO_I)".into());
        }
        ps7_pins.push(".EMIOGPIOO(ps7_gpio_o)".into());
        ps7_pins.push(".EMIOGPIOTN(ps7_gpio_tn)".into());
        let _ = writeln!(sv, "  assign GPIO_O = ps7_gpio_o[{}:0];", gpio_w - 1);
        let _ = writeln!(sv, "  assign GPIO_T = ps7_gpio_tn[{}:0];", gpio_w - 1);
    }
    ps7_pins.extend(axi_ps7_conns);
    let _ = writeln!(sv, "  PS7 u_ps7 (\n    {}\n  );", ps7_pins.join(",\n    "));
    sv.push_str("endmodule\n");
    Ok((sv, ports, String::new()))
}

fn emit_proc_sys_reset(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let ext_hi = comp.param_bool("C_EXT_RESET_HIGH", false);
    let aux_hi = comp.param_bool("C_AUX_RESET_HIGH", false);
    let mut ports = BTreeMap::new();
    for (n, dir, w) in [
        ("slowest_sync_clk", PortDir::In, 1),
        ("ext_reset_in", PortDir::In, 1),
        ("aux_reset_in", PortDir::In, 1),
        ("mb_debug_sys_rst", PortDir::In, 1),
        ("dcm_locked", PortDir::In, 1),
        ("mb_reset", PortDir::Out, 1),
        ("bus_struct_reset", PortDir::Out, 1),
        ("peripheral_reset", PortDir::Out, 1),
        ("interconnect_aresetn", PortDir::Out, 1),
        ("peripheral_aresetn", PortDir::Out, 1),
    ] {
        ports.insert(n.into(), BdPort::sized(dir, w));
    }
    let ext_act = if ext_hi { "ext_s2" } else { "~ext_s2" };
    let aux_act = if aux_hi { "aux_s2" } else { "~aux_s2" };
    let sv = format!(
        "module {mod_name} (\n  \
           input slowest_sync_clk, input ext_reset_in, input aux_reset_in,\n  \
           input mb_debug_sys_rst, input dcm_locked,\n  \
           output reg mb_reset = 1'b1,\n  \
           output reg bus_struct_reset = 1'b1,\n  \
           output reg peripheral_reset = 1'b1,\n  \
           output reg interconnect_aresetn = 1'b0,\n  \
           output reg peripheral_aresetn = 1'b0\n);\n\
           \x20 reg ext_s1 = 1'b0, ext_s2 = 1'b0, aux_s1 = 1'b0, aux_s2 = 1'b0;\n\
           \x20 reg [4:0] cnt = 5'd0;\n\
           \x20 wire any_rst = ({ext_act}) | ({aux_act}) | mb_debug_sys_rst | ~dcm_locked;\n\
           \x20 always @(posedge slowest_sync_clk) begin\n\
           \x20   ext_s1 <= ext_reset_in; ext_s2 <= ext_s1;\n\
           \x20   aux_s1 <= aux_reset_in; aux_s2 <= aux_s1;\n\
           \x20   if (any_rst) begin\n\
           \x20     cnt <= 5'd0;\n\
           \x20     bus_struct_reset <= 1'b1; interconnect_aresetn <= 1'b0;\n\
           \x20     peripheral_reset <= 1'b1; peripheral_aresetn <= 1'b0;\n\
           \x20     mb_reset <= 1'b1;\n\
           \x20   end else begin\n\
           \x20     if (cnt != 5'd31) cnt <= cnt + 5'd1;\n\
           \x20     if (cnt >= 5'd8) begin bus_struct_reset <= 1'b0; interconnect_aresetn <= 1'b1; end\n\
           \x20     if (cnt >= 5'd16) begin peripheral_reset <= 1'b0; peripheral_aresetn <= 1'b1; end\n\
           \x20     if (cnt >= 5'd24) mb_reset <= 1'b0;\n\
           \x20   end\n\
           \x20 end\n\
         endmodule\n"
    );
    Ok((sv, ports, String::new()))
}

fn emit_axi_interconnect(
    comp: &BdComp,
    parent: &BdDesign,
    mod_name: &str,
) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let num_si = (comp.param_u64("NUM_SI", 1) as usize).clamp(1, 4);
    let num_mi = (comp.param_u64("NUM_MI", 1) as usize).clamp(1, 16);

    let mut ports = BTreeMap::new();
    ports.insert("ACLK".into(), BdPort::sized(PortDir::In, 1));
    ports.insert("ARESETN".into(), BdPort::sized(PortDir::In, 1));
    for i in 0..num_si {
        ports.insert(format!("S{i:02}_ACLK"), BdPort::sized(PortDir::In, 1));
        ports.insert(format!("S{i:02}_ARESETN"), BdPort::sized(PortDir::In, 1));
    }
    for j in 0..num_mi {
        ports.insert(format!("M{j:02}_ACLK"), BdPort::sized(PortDir::In, 1));
        ports.insert(format!("M{j:02}_ARESETN"), BdPort::sized(PortDir::In, 1));
    }

    let mut s_cfgs = Vec::with_capacity(num_si);
    for i in 0..num_si {
        let ifn = format!("S{i:02}_AXI");
        let cfg = resolve_axi_port_cfg(parent, comp, &ifn);
        for (sig, w, m_out) in cfg.signals() {
            ports.insert(cfg.pin(sig), BdPort::sized(if m_out { PortDir::In } else { PortDir::Out }, w));
        }
        s_cfgs.push(cfg);
    }

    let mut m_cfgs = Vec::with_capacity(num_mi);
    for j in 0..num_mi {
        let ifn = format!("M{j:02}_AXI");
        let cfg = resolve_axi_port_cfg(parent, comp, &ifn);
        for (sig, w, m_out) in cfg.signals() {
            ports.insert(cfg.pin(sig), BdPort::sized(if m_out { PortDir::Out } else { PortDir::In }, w));
        }
        m_cfgs.push(cfg);
    }

    // Resolve address windows per M{j:02}_AXI by tracing connected slave component.
    let mut windows: Vec<(u64, u64)> = Vec::with_capacity(num_mi);
    for j in 0..num_mi {
        let m_ep = format!("{}/M{j:02}_AXI", comp.name);
        let slave_name = parent
            .if_nets
            .iter()
            .filter(|n| n.endpoints.iter().any(|e| e == &m_ep))
            .flat_map(|n| n.endpoints.iter())
            .filter(|e| *e != &m_ep)
            .find_map(|e| e.split_once('/').map(|(c, _)| c));
        let seg = slave_name.and_then(|sn| {
            parent
                .addr_segs
                .iter()
                .find(|s| s.target.split('/').nth(1) == Some(sn))
        });
        if let Some(s) = seg {
            let mask = !(s.range.next_power_of_two().saturating_sub(1));
            windows.push((s.offset & mask, mask));
        } else {
            let base = 0x4000_0000u64 + (j as u64) * 0x0010_0000;
            windows.push((base, !0xFFFFu64));
        }
    }

    // Emit AXI crossbar + AXI3<->AXI4<->AXI4LITE decode & response adapter.
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} (\n  {}\n);\n", decls.join(",\n  "));

    let dw = s_cfgs.iter().chain(&m_cfgs).map(|c| c.data_w).max().unwrap_or(32).max(32);
    let aw = s_cfgs.iter().map(|c| c.addr_w).max().unwrap_or(32).max(32);
    let idw = s_cfgs.iter().map(|c| c.id_w).max().unwrap_or(0).max(1);
    let lw = s_cfgs.iter().chain(&m_cfgs).map(|c| c.len_w).max().unwrap_or(8).max(4);
    let pad_w = |expr: &str, from_w: u32, to_w: u32| -> String {
        if from_w == to_w {
            expr.to_string()
        } else if from_w > to_w {
            format!("{expr}[{}:0]", to_w - 1)
        } else {
            format!("{{{}'d0, {expr}}}", to_w - from_w)
        }
    };

    // Round-robin multi-SI arbitration (independent write & read channels).
    let _ = writeln!(sv, "  reg [1:0] wr_si = 2'd0, wr_rr = 2'd0, wr_gnt = 2'd0;");
    let _ = writeln!(sv, "  reg [1:0] rd_si = 2'd0, rd_rr = 2'd0, rd_gnt = 2'd0;");
    let _ = writeln!(sv, "  reg wr_gnt_v = 1'b0, rd_gnt_v = 1'b0;");
    let _ = writeln!(sv, "  reg [{}:0] wr_sel = 0, rd_sel = 0;", num_mi);
    let _ = writeln!(sv, "  reg wr_act = 1'b0, rd_act = 1'b0, decerr_b = 1'b0, decerr_w_done = 1'b0, decerr_r = 1'b0;");
    let _ = writeln!(sv, "  reg [{}:0] wr_id = 0, rd_id = 0;", idw - 1);

    let _ = writeln!(sv, "  always @* begin");
    let _ = writeln!(sv, "    wr_gnt_v = 1'b0; wr_gnt = 2'd0;");
    if num_si == 1 {
        let _ = writeln!(sv, "    if ({}) begin wr_gnt_v = 1'b1; wr_gnt = 2'd0; end", s_cfgs[0].pin("awvalid"));
    } else {
        let _ = writeln!(sv, "    case (wr_rr)");
        for r in 0..num_si {
            let _ = write!(sv, "      2'd{r}: ");
            for step in 0..num_si {
                let idx = (r + step) % num_si;
                if step > 0 {
                    let _ = write!(sv, " else ");
                }
                let _ = write!(sv, "if ({}) begin wr_gnt_v = 1'b1; wr_gnt = 2'd{idx}; end", s_cfgs[idx].pin("awvalid"));
            }
            let _ = writeln!(sv);
        }
        let _ = writeln!(sv, "      default: ;");
        let _ = writeln!(sv, "    endcase");
    }
    let _ = writeln!(sv, "    rd_gnt_v = 1'b0; rd_gnt = 2'd0;");
    if num_si == 1 {
        let _ = writeln!(sv, "    if ({}) begin rd_gnt_v = 1'b1; rd_gnt = 2'd0; end", s_cfgs[0].pin("arvalid"));
    } else {
        let _ = writeln!(sv, "    case (rd_rr)");
        for r in 0..num_si {
            let _ = write!(sv, "      2'd{r}: ");
            for step in 0..num_si {
                let idx = (r + step) % num_si;
                if step > 0 {
                    let _ = write!(sv, " else ");
                }
                let _ = write!(sv, "if ({}) begin rd_gnt_v = 1'b1; rd_gnt = 2'd{idx}; end", s_cfgs[idx].pin("arvalid"));
            }
            let _ = writeln!(sv);
        }
        let _ = writeln!(sv, "      default: ;");
        let _ = writeln!(sv, "    endcase");
    }
    let _ = writeln!(sv, "  end");

    let _ = writeln!(sv, "  wire [1:0] wr_cur_si = (wr_act | decerr_b) ? wr_si : wr_gnt;");
    let _ = writeln!(sv, "  wire [1:0] rd_cur_si = (rd_act | decerr_r) ? rd_si : rd_gnt;");
    let _ = writeln!(sv, "  reg cb_awvalid, cb_wvalid, cb_wlast, cb_bready, cb_arvalid, cb_rready;");
    let _ = writeln!(sv, "  reg [{}:0] cb_awaddr, cb_araddr;", aw - 1);
    let _ = writeln!(sv, "  reg [2:0] cb_awprot, cb_arprot, cb_awsize, cb_arsize;");
    let _ = writeln!(sv, "  reg [1:0] cb_awburst, cb_arburst;");
    let _ = writeln!(sv, "  reg [{}:0] cb_awlen, cb_arlen;", lw - 1);
    let _ = writeln!(sv, "  reg [{}:0] cb_wdata; reg [{}:0] cb_wstrb;", dw - 1, (dw / 8) - 1);
    let _ = writeln!(sv, "  reg [{}:0] cb_awid, cb_arid;", idw - 1);
    let _ = writeln!(sv, "  always @* begin");
    let _ = writeln!(sv, "    cb_awvalid = 1'b0; cb_awaddr = {aw}'d0; cb_awprot = 3'd0; cb_awlen = {lw}'d0; cb_awsize = 3'd2; cb_awburst = 2'b01; cb_awid = {idw}'d0;");
    let _ = writeln!(sv, "    case (wr_gnt)");
    for (i, sc) in s_cfgs.iter().enumerate() {
        let awlen_e = if sc.is_lite { format!("{lw}'d0") } else { pad_w(&sc.pin("awlen"), sc.len_w, lw) };
        let awsz_e = if sc.is_lite { "3'd2".into() } else { sc.pin("awsize") };
        let awbu_e = if sc.is_lite { "2'b01".into() } else { sc.pin("awburst") };
        let awid_e = if !sc.is_lite && sc.id_w > 0 { pad_w(&sc.pin("awid"), sc.id_w, idw) } else { format!("{idw}'d0") };
        let _ = writeln!(
            sv,
            "      2'd{i}: begin cb_awvalid = {}; cb_awaddr = {}; cb_awprot = {}; cb_awlen = {awlen_e}; cb_awsize = {awsz_e}; cb_awburst = {awbu_e}; cb_awid = {awid_e}; end",
            sc.pin("awvalid"),
            pad_w(&sc.pin("awaddr"), sc.addr_w, aw),
            sc.pin("awprot")
        );
    }
    let _ = writeln!(sv, "      default: ;");
    let _ = writeln!(sv, "    endcase");
    let _ = writeln!(sv, "    cb_wvalid = 1'b0; cb_wdata = {dw}'d0; cb_wstrb = {}'d0; cb_wlast = 1'b1; cb_bready = 1'b0;", dw / 8);
    let _ = writeln!(sv, "    case (wr_cur_si)");
    for (i, sc) in s_cfgs.iter().enumerate() {
        let wlast_e = if sc.is_lite { "1'b1".into() } else { sc.pin("wlast") };
        let _ = writeln!(
            sv,
            "      2'd{i}: begin cb_wvalid = {}; cb_wdata = {}; cb_wstrb = {}; cb_wlast = {wlast_e}; cb_bready = {}; end",
            sc.pin("wvalid"),
            pad_w(&sc.pin("wdata"), sc.data_w, dw),
            pad_w(&sc.pin("wstrb"), sc.data_w / 8, dw / 8),
            sc.pin("bready")
        );
    }
    let _ = writeln!(sv, "      default: ;");
    let _ = writeln!(sv, "    endcase");
    let _ = writeln!(sv, "    cb_arvalid = 1'b0; cb_araddr = {aw}'d0; cb_arprot = 3'd0; cb_arlen = {lw}'d0; cb_arsize = 3'd2; cb_arburst = 2'b01; cb_arid = {idw}'d0;");
    let _ = writeln!(sv, "    case (rd_gnt)");
    for (i, sc) in s_cfgs.iter().enumerate() {
        let arlen_e = if sc.is_lite { format!("{lw}'d0") } else { pad_w(&sc.pin("arlen"), sc.len_w, lw) };
        let arsz_e = if sc.is_lite { "3'd2".into() } else { sc.pin("arsize") };
        let arbu_e = if sc.is_lite { "2'b01".into() } else { sc.pin("arburst") };
        let arid_e = if !sc.is_lite && sc.id_w > 0 { pad_w(&sc.pin("arid"), sc.id_w, idw) } else { format!("{idw}'d0") };
        let _ = writeln!(
            sv,
            "      2'd{i}: begin cb_arvalid = {}; cb_araddr = {}; cb_arprot = {}; cb_arlen = {arlen_e}; cb_arsize = {arsz_e}; cb_arburst = {arbu_e}; cb_arid = {arid_e}; end",
            sc.pin("arvalid"),
            pad_w(&sc.pin("araddr"), sc.addr_w, aw),
            sc.pin("arprot")
        );
    }
    let _ = writeln!(sv, "      default: ;");
    let _ = writeln!(sv, "    endcase");
    let _ = writeln!(sv, "    cb_rready = 1'b0;");
    let _ = writeln!(sv, "    case (rd_cur_si)");
    for (i, sc) in s_cfgs.iter().enumerate() {
        let _ = writeln!(sv, "      2'd{i}: cb_rready = {};", sc.pin("rready"));
    }
    let _ = writeln!(sv, "      default: ;");
    let _ = writeln!(sv, "    endcase");
    let _ = writeln!(sv, "  end");

    // Address decode + active windows.
    let mut wr_match_terms = Vec::new();
    let mut rd_match_terms = Vec::new();
    for (j, (base, mask)) in windows.iter().enumerate() {
        let _ = writeln!(
            sv,
            "  wire wr_hit_{j} = (cb_awaddr & 32'h{:08X}) == 32'h{:08X};",
            (*mask) as u32,
            (*base) as u32
        );
        let _ = writeln!(
            sv,
            "  wire rd_hit_{j} = (cb_araddr & 32'h{:08X}) == 32'h{:08X};",
            (*mask) as u32,
            (*base) as u32
        );
        wr_match_terms.push(format!("wr_hit_{j}"));
        rd_match_terms.push(format!("rd_hit_{j}"));
    }
    let _ = writeln!(sv, "  wire wr_any_hit = {};", wr_match_terms.join(" | "));
    let _ = writeln!(sv, "  wire rd_any_hit = {};", rd_match_terms.join(" | "));

    // Forward crossbar requests to decoded MI slave.
    for (j, mc) in m_cfgs.iter().enumerate() {
        let w_en = format!("(wr_hit_{j} & ~wr_act & ~decerr_b & wr_gnt_v)");
        let d_en = format!("(wr_act && wr_sel == {j})");
        let r_en = format!("(rd_hit_{j} & ~rd_act & ~decerr_r & rd_gnt_v)");
        let _ = writeln!(sv, "  assign {} = cb_awvalid & {w_en};", mc.pin("awvalid"));
        let _ = writeln!(sv, "  assign {} = {};", mc.pin("awaddr"), pad_w("cb_awaddr", aw, mc.addr_w));
        let _ = writeln!(sv, "  assign {} = cb_awprot;", mc.pin("awprot"));
        let _ = writeln!(sv, "  assign {} = cb_wvalid & (({w_en} & cb_awvalid) | {d_en});", mc.pin("wvalid"));
        let _ = writeln!(sv, "  assign {} = {};", mc.pin("wdata"), pad_w("cb_wdata", dw, mc.data_w));
        let _ = writeln!(sv, "  assign {} = {};", mc.pin("wstrb"), pad_w("cb_wstrb", dw / 8, mc.data_w / 8));
        let _ = writeln!(sv, "  assign {} = cb_bready & {d_en};", mc.pin("bready"));
        let _ = writeln!(sv, "  assign {} = cb_arvalid & {r_en};", mc.pin("arvalid"));
        let _ = writeln!(sv, "  assign {} = {};", mc.pin("araddr"), pad_w("cb_araddr", aw, mc.addr_w));
        let _ = writeln!(sv, "  assign {} = cb_arprot;", mc.pin("arprot"));
        let _ = writeln!(sv, "  assign {} = cb_rready & (rd_act && rd_sel == {j});", mc.pin("rready"));
        if !mc.is_lite {
            let _ = writeln!(sv, "  assign {} = {};", mc.pin("awlen"), pad_w("cb_awlen", lw, mc.len_w));
            let _ = writeln!(sv, "  assign {} = cb_awsize;", mc.pin("awsize"));
            let _ = writeln!(sv, "  assign {} = cb_awburst;", mc.pin("awburst"));
            let _ = writeln!(sv, "  assign {} = 0;", mc.pin("awlock"));
            let _ = writeln!(sv, "  assign {} = 4'b0011;", mc.pin("awcache"));
            let _ = writeln!(sv, "  assign {} = 4'd0;", mc.pin("awqos"));
            let _ = writeln!(sv, "  assign {} = cb_wlast;", mc.pin("wlast"));
            let _ = writeln!(sv, "  assign {} = {};", mc.pin("arlen"), pad_w("cb_arlen", lw, mc.len_w));
            let _ = writeln!(sv, "  assign {} = cb_arsize;", mc.pin("arsize"));
            let _ = writeln!(sv, "  assign {} = cb_arburst;", mc.pin("arburst"));
            let _ = writeln!(sv, "  assign {} = 0;", mc.pin("arlock"));
            let _ = writeln!(sv, "  assign {} = 4'b0011;", mc.pin("arcache"));
            let _ = writeln!(sv, "  assign {} = 4'd0;", mc.pin("arqos"));
            if mc.id_w > 0 {
                let awid_fwd = pad_w("cb_awid", idw, mc.id_w);
                let arid_fwd = pad_w("cb_arid", idw, mc.id_w);
                let _ = writeln!(sv, "  assign {} = {awid_fwd};", mc.pin("awid"));
                let _ = writeln!(sv, "  assign {} = {arid_fwd};", mc.pin("arid"));
                if mc.is_axi3 {
                    let _ = writeln!(sv, "  assign {} = {};", mc.pin("wid"), pad_w("wr_id", idw, mc.id_w));
                }
            }
        }
    }

    // Combinational response mux back to active SI + DECERR when unmapped.
    let mut awr_cases = Vec::new();
    let mut wrdy_cases = Vec::new();
    let mut bv_cases = Vec::new();
    let mut bresp_cases = Vec::new();
    let mut arr_cases = Vec::new();
    let mut rv_cases = Vec::new();
    let mut rdata_cases = Vec::new();
    let mut rresp_cases = Vec::new();
    let mut rlast_cases = Vec::new();
    for (j, mc) in m_cfgs.iter().enumerate() {
        awr_cases.push(format!("    {j}: awr_m = {};", mc.pin("awready")));
        wrdy_cases.push(format!("    {j}: wr_m = {};", mc.pin("wready")));
        bv_cases.push(format!("    {j}: bv_m = {};", mc.pin("bvalid")));
        bresp_cases.push(format!("    {j}: bresp_m = {};", mc.pin("bresp")));
        arr_cases.push(format!("    {j}: arr_m = {};", mc.pin("arready")));
        rv_cases.push(format!("    {j}: rv_m = {};", mc.pin("rvalid")));
        rdata_cases.push(format!("    {j}: rdata_m = {};", pad_w(&mc.pin("rdata"), mc.data_w, dw)));
        rresp_cases.push(format!("    {j}: rresp_m = {};", mc.pin("rresp")));
        rlast_cases.push(format!("    {j}: rlast_m = {};", if mc.is_lite { "1'b1".into() } else { mc.pin("rlast") }));
    }

    let _ = writeln!(sv, "  reg [{}:0] wr_next, rd_next;", num_mi);
    let _ = writeln!(sv, "  reg awr_m, wr_m, bv_m, arr_m, rv_m, rlast_m;");
    let _ = writeln!(sv, "  reg [1:0] bresp_m, rresp_m; reg [{}:0] rdata_m;", dw - 1);
    let _ = writeln!(sv, "  always @* begin");
    let _ = writeln!(sv, "    wr_next = {num_mi}; rd_next = {num_mi};");
    for j in (0..num_mi).rev() {
        let _ = writeln!(sv, "    if (wr_hit_{j}) wr_next = {j};");
        let _ = writeln!(sv, "    if (rd_hit_{j}) rd_next = {j};");
    }
    let _ = writeln!(sv, "    awr_m = ~wr_any_hit; wr_m = 1'b0; bv_m = 1'b0; bresp_m = 2'b11;");
    let _ = writeln!(sv, "    case (wr_act ? wr_sel : wr_next)\n{}\n    endcase", awr_cases.join("\n"));
    let _ = writeln!(sv, "    case (wr_act ? wr_sel : wr_next)\n{}\n    endcase", wrdy_cases.join("\n"));
    let _ = writeln!(sv, "    case (wr_sel)\n{}\n    endcase", bv_cases.join("\n"));
    let _ = writeln!(sv, "    case (wr_sel)\n{}\n    endcase", bresp_cases.join("\n"));
    let _ = writeln!(sv, "    arr_m = ~rd_any_hit; rv_m = 1'b0; rdata_m = 0; rresp_m = 2'b11; rlast_m = 1'b1;");
    let _ = writeln!(sv, "    case (rd_act ? rd_sel : rd_next)\n{}\n    endcase", arr_cases.join("\n"));
    let _ = writeln!(sv, "    case (rd_sel)\n{}\n    endcase", rv_cases.join("\n"));
    let _ = writeln!(sv, "    case (rd_sel)\n{}\n    endcase", rdata_cases.join("\n"));
    let _ = writeln!(sv, "    case (rd_sel)\n{}\n    endcase", rresp_cases.join("\n"));
    let _ = writeln!(sv, "    case (rd_sel)\n{}\n    endcase", rlast_cases.join("\n"));
    let _ = writeln!(sv, "  end");

    let _ = writeln!(sv, "  wire cb_awready = ~wr_act & ~decerr_b & wr_gnt_v & awr_m;");
    let _ = writeln!(sv, "  wire cb_wready = decerr_b ? ~decerr_w_done : (wr_act ? wr_m : (wr_gnt_v & wr_any_hit & cb_awvalid & wr_m));");
    let _ = writeln!(sv, "  wire cb_bvalid = decerr_b ? decerr_w_done : (wr_act & bv_m);");
    let _ = writeln!(sv, "  wire [1:0] cb_bresp = decerr_b ? 2'b11 : bresp_m;");
    let _ = writeln!(sv, "  wire cb_arready = ~rd_act & ~decerr_r & rd_gnt_v & arr_m;");
    let _ = writeln!(sv, "  wire cb_rvalid = decerr_r ? 1'b1 : (rd_act & rv_m);");
    let _ = writeln!(sv, "  wire [1:0] cb_rresp = decerr_r ? 2'b11 : rresp_m;");
    let _ = writeln!(sv, "  wire cb_rlast = decerr_r ? 1'b1 : rlast_m;");

    for (i, sc) in s_cfgs.iter().enumerate() {
        let _ = writeln!(sv, "  assign {} = cb_awready & (wr_gnt == 2'd{i});", sc.pin("awready"));
        let _ = writeln!(sv, "  assign {} = cb_wready & (wr_cur_si == 2'd{i});", sc.pin("wready"));
        let _ = writeln!(sv, "  assign {} = cb_bvalid & ((wr_act | decerr_b) && wr_si == 2'd{i});", sc.pin("bvalid"));
        let _ = writeln!(sv, "  assign {} = cb_bresp;", sc.pin("bresp"));
        let _ = writeln!(sv, "  assign {} = cb_arready & (rd_gnt == 2'd{i});", sc.pin("arready"));
        let _ = writeln!(sv, "  assign {} = cb_rvalid & ((rd_act | decerr_r) && rd_si == 2'd{i});", sc.pin("rvalid"));
        let _ = writeln!(sv, "  assign {} = {};", sc.pin("rdata"), pad_w("rdata_m", dw, sc.data_w));
        let _ = writeln!(sv, "  assign {} = cb_rresp;", sc.pin("rresp"));
        if !sc.is_lite {
            let _ = writeln!(sv, "  assign {} = cb_rlast;", sc.pin("rlast"));
            if sc.id_w > 0 {
                let _ = writeln!(sv, "  assign {} = {};", sc.pin("bid"), pad_w("wr_id", idw, sc.id_w));
                let _ = writeln!(sv, "  assign {} = {};", sc.pin("rid"), pad_w("rd_id", idw, sc.id_w));
            }
        }
    }

    let next_rr_fn = |var: &str| {
        if num_si <= 1 {
            "2'd0".to_string()
        } else {
            format!("({var} == 2'd{}) ? 2'd0 : ({var} + 2'd1)", num_si - 1)
        }
    };
    let wr_rr_next = next_rr_fn("wr_si");
    let rd_rr_next = next_rr_fn("rd_si");
    let _ = writeln!(sv, "  always @(posedge ACLK) begin");
    let _ = writeln!(sv, "    if (!ARESETN) begin wr_act <= 1'b0; rd_act <= 1'b0; decerr_b <= 1'b0; decerr_w_done <= 1'b0; decerr_r <= 1'b0; wr_sel <= 0; rd_sel <= 0; wr_id <= 0; rd_id <= 0; wr_si <= 2'd0; rd_si <= 2'd0; wr_rr <= 2'd0; rd_rr <= 2'd0; end");
    let _ = writeln!(sv, "    else begin");
    let _ = writeln!(sv, "      if (~wr_act && ~decerr_b && cb_awvalid && cb_awready) begin");
    let _ = writeln!(sv, "        wr_si <= wr_gnt; wr_id <= cb_awid;");
    let _ = writeln!(sv, "        if (wr_any_hit) begin wr_act <= 1'b1; wr_sel <= wr_next; end else begin decerr_b <= 1'b1; decerr_w_done <= 1'b0; end");
    let _ = writeln!(sv, "      end");
    let _ = writeln!(sv, "      if (decerr_b && ~decerr_w_done && cb_wvalid && cb_wready && cb_wlast) decerr_w_done <= 1'b1;");
    let _ = writeln!(sv, "      if (decerr_b && decerr_w_done && cb_bready) begin decerr_b <= 1'b0; decerr_w_done <= 1'b0; wr_rr <= {wr_rr_next}; end");
    let _ = writeln!(sv, "      if (wr_act && bv_m && cb_bready) begin wr_act <= 1'b0; wr_rr <= {wr_rr_next}; end");
    let _ = writeln!(sv, "      if (~rd_act && ~decerr_r && cb_arvalid && cb_arready) begin");
    let _ = writeln!(sv, "        rd_si <= rd_gnt; rd_id <= cb_arid;");
    let _ = writeln!(sv, "        if (rd_any_hit) begin rd_act <= 1'b1; rd_sel <= rd_next; end else decerr_r <= 1'b1;");
    let _ = writeln!(sv, "      end");
    let _ = writeln!(sv, "      if (decerr_r && cb_rready) begin decerr_r <= 1'b0; rd_rr <= {rd_rr_next}; end");
    let _ = writeln!(sv, "      if (rd_act && rv_m && cb_rready && rlast_m) begin rd_act <= 1'b0; rd_rr <= {rd_rr_next}; end");
    let _ = writeln!(sv, "    end");
    let _ = writeln!(sv, "  end\nendmodule\n");
    Ok((sv, ports, String::new()))
}

fn add_axil_ports(ports: &mut BTreeMap<String, BdPort>, pfx: &str, aw: u32, dw: u32) {
    for (n, dir, w) in [
        (format!("{pfx}_aclk"), PortDir::In, 1u32),
        (format!("{pfx}_aresetn"), PortDir::In, 1),
        (format!("{pfx}_awvalid"), PortDir::In, 1),
        (format!("{pfx}_awready"), PortDir::Out, 1),
        (format!("{pfx}_awaddr"), PortDir::In, aw),
        (format!("{pfx}_awprot"), PortDir::In, 3),
        (format!("{pfx}_wvalid"), PortDir::In, 1),
        (format!("{pfx}_wready"), PortDir::Out, 1),
        (format!("{pfx}_wdata"), PortDir::In, dw),
        (format!("{pfx}_wstrb"), PortDir::In, dw / 8),
        (format!("{pfx}_bvalid"), PortDir::Out, 1),
        (format!("{pfx}_bready"), PortDir::In, 1),
        (format!("{pfx}_bresp"), PortDir::Out, 2),
        (format!("{pfx}_arvalid"), PortDir::In, 1),
        (format!("{pfx}_arready"), PortDir::Out, 1),
        (format!("{pfx}_araddr"), PortDir::In, aw),
        (format!("{pfx}_arprot"), PortDir::In, 3),
        (format!("{pfx}_rvalid"), PortDir::Out, 1),
        (format!("{pfx}_rready"), PortDir::In, 1),
        (format!("{pfx}_rdata"), PortDir::Out, dw),
        (format!("{pfx}_rresp"), PortDir::Out, 2),
    ] {
        ports.insert(n, BdPort::sized(dir, w));
    }
}

fn emit_axi_gpio(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let w1 = comp.param_u64("C_GPIO_WIDTH", 32).clamp(1, 32) as u32;
    let w2 = comp.param_u64("C_GPIO2_WIDTH", 32).clamp(1, 32) as u32;
    let dual = comp.param_bool("C_IS_DUAL", false);
    let irq = comp.param_bool("C_INTERRUPT_PRESENT", false);
    let all_in1 = comp.param_bool("C_ALL_INPUTS", false);
    let all_in2 = comp.param_bool("C_ALL_INPUTS_2", false);
    let mut ports = BTreeMap::new();
    add_axil_ports(&mut ports, "s_axi", 9, 32);
    ports.insert("gpio_io_i".into(), BdPort::sized(PortDir::In, w1));
    ports.insert("gpio_io_o".into(), BdPort::sized(PortDir::Out, w1));
    ports.insert("gpio_io_t".into(), BdPort::sized(PortDir::Out, w1));
    if dual {
        ports.insert("gpio2_io_i".into(), BdPort::sized(PortDir::In, w2));
        ports.insert("gpio2_io_o".into(), BdPort::sized(PortDir::Out, w2));
        ports.insert("gpio2_io_t".into(), BdPort::sized(PortDir::Out, w2));
    }
    if irq {
        ports.insert("ip2intc_irpt".into(), BdPort::sized(PortDir::Out, 1));
    }
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} (\n  {}\n);\n", decls.join(",\n  "));
    let tri1_def = if all_in1 { (1u64 << w1) - 1 } else { 0 };
    let tri2_def = if all_in2 { (1u64 << w2) - 1 } else { 0 };
    let _ = writeln!(sv, "  reg [{}:0] r_data1 = 0, r_tri1 = {w1}'h{:x};", w1 - 1, tri1_def);
    if dual {
        let _ = writeln!(sv, "  reg [{}:0] r_data2 = 0, r_tri2 = {w2}'h{:x};", w2 - 1, tri2_def);
    }
    let _ = writeln!(sv, "  reg [1:0] ier = 0, isr = 0; reg gier = 0;");
    let _ = writeln!(sv, "  reg aw_seen = 0, w_seen = 0, bv = 0, arr = 0, rv = 0; reg [8:0] aw_a = 0; reg [31:0] w_d = 0, rd_d = 0;");
    let _ = writeln!(sv, "  assign s_axi_awready = ~aw_seen & ~bv; assign s_axi_wready = ~w_seen & ~bv; assign s_axi_bvalid = bv; assign s_axi_bresp = 2'b00;");
    let _ = writeln!(sv, "  assign s_axi_arready = arr; assign s_axi_rvalid = rv; assign s_axi_rdata = rd_d; assign s_axi_rresp = 2'b00;");
    let _ = writeln!(sv, "  assign gpio_io_o = r_data1; assign gpio_io_t = r_tri1;");
    if dual {
        let _ = writeln!(sv, "  assign gpio2_io_o = r_data2; assign gpio2_io_t = r_tri2;");
    }
    if irq {
        let _ = writeln!(sv, "  assign ip2intc_irpt = gier & |(isr & ier);");
    }
    let _ = writeln!(sv, "  reg [{}:0] prev_in1 = 0;", w1 - 1);
    let _ = writeln!(sv, "  always @(posedge s_axi_aclk) begin");
    let _ = writeln!(sv, "    if (!s_axi_aresetn) begin");
    let _ = writeln!(sv, "      aw_seen <= 0; w_seen <= 0; bv <= 0; arr <= 0; rv <= 0; aw_a <= 0; w_d <= 0; r_data1 <= 0; r_tri1 <= {w1}'h{tri1_def:x}; ier <= 0; isr <= 0; gier <= 0; rd_d <= 0; prev_in1 <= 0;");
    if dual {
        let _ = writeln!(sv, "      r_data2 <= 0; r_tri2 <= {w2}'h{tri2_def:x};");
    }
    let _ = writeln!(sv, "    end else begin");
    let _ = writeln!(sv, "      prev_in1 <= gpio_io_i; if (gpio_io_i != prev_in1) isr[0] <= 1'b1;");
    let _ = writeln!(sv, "      if (s_axi_awvalid && s_axi_awready) begin aw_seen <= 1'b1; aw_a <= s_axi_awaddr; end");
    let _ = writeln!(sv, "      if (s_axi_wvalid && s_axi_wready) begin w_seen <= 1'b1; w_d <= s_axi_wdata; end");
    let _ = writeln!(sv, "      if (aw_seen && w_seen && ~bv) begin");
    let _ = writeln!(sv, "        aw_seen <= 1'b0; w_seen <= 1'b0; bv <= 1'b1;");
    let _ = writeln!(sv, "        case (aw_a[8:2])");
    let _ = writeln!(sv, "          7'h00: r_data1 <= w_d[{}:0];", w1 - 1);
    let _ = writeln!(sv, "          7'h01: r_tri1 <= w_d[{}:0];", w1 - 1);
    if dual {
        let _ = writeln!(sv, "          7'h02: r_data2 <= w_d[{}:0];", w2 - 1);
        let _ = writeln!(sv, "          7'h03: r_tri2 <= w_d[{}:0];", w2 - 1);
    }
    let _ = writeln!(sv, "          7'h47: gier <= w_d[31];");
    let _ = writeln!(sv, "          7'h48: isr <= isr ^ w_d[1:0];");
    let _ = writeln!(sv, "          7'h4A: ier <= w_d[1:0];");
    let _ = writeln!(sv, "          default: ;");
    let _ = writeln!(sv, "        endcase");
    let _ = writeln!(sv, "      end else if (bv && s_axi_bready) bv <= 1'b0;");
    let _ = writeln!(sv, "      arr <= (~arr && s_axi_arvalid && ~rv);");
    let _ = writeln!(sv, "      if (~arr && s_axi_arvalid && ~rv) begin");
    let _ = writeln!(sv, "        rv <= 1'b1;");
    let _ = writeln!(sv, "        case (s_axi_araddr[8:2])");
    let pad1 = if w1 < 32 { format!("{{{}'d0, gpio_io_i}}", 32 - w1) } else { "gpio_io_i".into() };
    let _ = writeln!(sv, "          7'h00: rd_d <= {pad1};");
    let _ = writeln!(sv, "          7'h01: rd_d <= r_tri1;");
    if dual {
        let pad2 = if w2 < 32 { format!("{{{}'d0, gpio2_io_i}}", 32 - w2) } else { "gpio2_io_i".into() };
        let _ = writeln!(sv, "          7'h02: rd_d <= {pad2};");
        let _ = writeln!(sv, "          7'h03: rd_d <= r_tri2;");
    }
    let _ = writeln!(sv, "          7'h47: rd_d <= {{gier, 31'd0}};");
    let _ = writeln!(sv, "          7'h48: rd_d <= {{30'd0, isr}};");
    let _ = writeln!(sv, "          7'h4A: rd_d <= {{30'd0, ier}};");
    let _ = writeln!(sv, "          default: rd_d <= 32'd0;");
    let _ = writeln!(sv, "        endcase");
    let _ = writeln!(sv, "      end else if (rv && s_axi_rready) rv <= 1'b0;");
    let _ = writeln!(sv, "    end\n  end\nendmodule\n");
    Ok((sv, ports, String::new()))
}

fn emit_axi_uartlite(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let clk_hz = comp.param_u64("C_S_AXI_ACLK_FREQ_HZ", 100_000_000);
    let baud = comp.param_u64("C_BAUDRATE", 9600).max(1);
    let div = (clk_hz / (baud * 16)).max(1);
    let mut ports = BTreeMap::new();
    add_axil_ports(&mut ports, "s_axi", 4, 32);
    ports.insert("rx".into(), BdPort::sized(PortDir::In, 1));
    ports.insert("tx".into(), BdPort::sized(PortDir::Out, 1));
    ports.insert("interrupt".into(), BdPort::sized(PortDir::Out, 1));
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let sv = format!(
        "module {mod_name} (\n  {}\n);\n\
         \x20 reg aw_seen = 0, w_seen = 0, bv = 0, arr = 0, rv = 0; reg [3:0] aw_a = 0; reg [31:0] w_d = 0, rd_d = 0;\n\
         \x20 reg [7:0] tx_fifo [0:15]; reg [7:0] rx_fifo [0:15];\n\
         \x20 reg [4:0] tx_cnt = 0, rx_cnt = 0; reg [3:0] tx_wp = 0, tx_rp = 0, rx_wp = 0, rx_rp = 0;\n\
         \x20 reg en_irq = 0; reg [15:0] baud_cnt = 0; reg [3:0] tx_bit = 0; reg [9:0] tx_sh = 10'h3FF; reg tx_busy = 0;\n\
         \x20 assign s_axi_awready = ~aw_seen & ~bv; assign s_axi_wready = ~w_seen & ~bv; assign s_axi_bvalid = bv; assign s_axi_bresp = 2'b00;\n\
         \x20 assign s_axi_arready = arr; assign s_axi_rvalid = rv; assign s_axi_rdata = rd_d; assign s_axi_rresp = 2'b00;\n\
         \x20 assign tx = tx_sh[0]; assign interrupt = en_irq & ((rx_cnt != 0) | (tx_cnt == 0));\n\
         \x20 wire tx_full = tx_cnt == 5'd16, tx_empty = tx_cnt == 0, rx_full = rx_cnt == 5'd16, rx_valid = rx_cnt != 0;\n\
         \x20 always @(posedge s_axi_aclk) begin\n\
         \x20   if (!s_axi_aresetn) begin\n\
         \x20     aw_seen <= 0; w_seen <= 0; bv <= 0; arr <= 0; rv <= 0; aw_a <= 0; w_d <= 0; tx_cnt <= 0; rx_cnt <= 0; tx_wp <= 0; tx_rp <= 0; rx_wp <= 0; rx_rp <= 0;\n\
         \x20     en_irq <= 0; baud_cnt <= 0; tx_bit <= 0; tx_sh <= 10'h3FF; tx_busy <= 0; rd_d <= 0;\n\
         \x20   end else begin\n\
         \x20     if (~tx_busy && !tx_empty) begin tx_busy <= 1'b1; tx_sh <= {{1'b1, tx_fifo[tx_rp], 1'b0}}; tx_rp <= tx_rp + 1; tx_cnt <= tx_cnt - 1; tx_bit <= 4'd9; baud_cnt <= 0; end\n\
         \x20     else if (tx_busy) begin\n\
         \x20       if (baud_cnt >= {div_m1}) begin baud_cnt <= 0; tx_sh <= {{1'b1, tx_sh[9:1]}}; if (tx_bit == 0) tx_busy <= 0; else tx_bit <= tx_bit - 1; end\n\
         \x20       else baud_cnt <= baud_cnt + 1;\n\
         \x20     end\n\
         \x20     if (s_axi_awvalid && s_axi_awready) begin aw_seen <= 1'b1; aw_a <= s_axi_awaddr; end\n\
         \x20     if (s_axi_wvalid && s_axi_wready) begin w_seen <= 1'b1; w_d <= s_axi_wdata; end\n\
         \x20     if (aw_seen && w_seen && ~bv) begin\n\
         \x20       aw_seen <= 1'b0; w_seen <= 1'b0; bv <= 1'b1;\n\
         \x20       if (aw_a[3:2] == 2'd1 && !tx_full) begin tx_fifo[tx_wp] <= w_d[7:0]; tx_wp <= tx_wp + 1; tx_cnt <= tx_cnt + 1; end\n\
         \x20       else if (aw_a[3:2] == 2'd3) begin\n\
         \x20         en_irq <= w_d[4];\n\
         \x20         if (w_d[0]) begin tx_cnt <= 0; tx_wp <= 0; tx_rp <= 0; end\n\
         \x20         if (w_d[1]) begin rx_cnt <= 0; rx_wp <= 0; rx_rp <= 0; end\n\
         \x20       end\n\
         \x20     end else if (bv && s_axi_bready) bv <= 1'b0;\n\
         \x20     arr <= (~arr && s_axi_arvalid && ~rv);\n\
         \x20     if (~arr && s_axi_arvalid && ~rv) begin\n\
         \x20       rv <= 1'b1;\n\
         \x20       case (s_axi_araddr[3:2])\n\
         \x20         2'd0: begin rd_d <= rx_valid ? {{24'd0, rx_fifo[rx_rp]}} : 32'd0; if (rx_valid) begin rx_rp <= rx_rp + 1; rx_cnt <= rx_cnt - 1; end end\n\
         \x20         2'd2: rd_d <= {{27'd0, en_irq, tx_full, tx_empty, rx_full, rx_valid}};\n\
         \x20         default: rd_d <= 32'd0;\n\
         \x20       endcase\n\
         \x20     end else if (rv && s_axi_rready) rv <= 1'b0;\n\
         \x20   end\n\
         \x20 end\n\
         endmodule\n",
        decls.join(",\n  "),
        div_m1 = (div * 16).saturating_sub(1).max(1)
    );
    Ok((sv, ports, String::new()))
}

fn emit_axi_bram_ctrl(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let dw = comp.param_u64("DATA_WIDTH", comp.param_u64("C_S_AXI_DATA_WIDTH", 32)) as u32;
    let aw = comp.param_u64("C_S_AXI_ADDR_WIDTH", 16) as u32;
    let single = comp.param_bool("SINGLE_PORT_BRAM", true) && comp.param_bool("C_SINGLE_PORT_BRAM", true);
    let is_lite = comp
        .param_str("PROTOCOL")
        .or_else(|| comp.param_str("C_S_AXI_PROTOCOL"))
        .is_some_and(|s| s.eq_ignore_ascii_case("AXI4LITE"));
    let cfg = AxiIfCfg {
        data_w: dw,
        addr_w: aw,
        id_w: if is_lite { 0 } else { comp.param_u64("ID_WIDTH", 1) as u32 },
        len_w: 8,
        is_lite,
        is_axi3: false,
        prefix: "s_axi".into(),
        upper: false,
    };
    let mut ports = BTreeMap::new();
    ports.insert("s_axi_aclk".into(), BdPort::sized(PortDir::In, 1));
    ports.insert("s_axi_aresetn".into(), BdPort::sized(PortDir::In, 1));
    for (sig, w, m_out) in cfg.signals() {
        ports.insert(cfg.pin(sig), BdPort::sized(if m_out { PortDir::In } else { PortDir::Out }, w));
    }
    let we_w = (dw / 8).max(1);
    let ports_list = if single { vec!["a"] } else { vec!["a", "b"] };
    for ch in &ports_list {
        for (sig, dir, w) in [
            ("rst", PortDir::Out, 1u32),
            ("clk", PortDir::Out, 1),
            ("en", PortDir::Out, 1),
            ("we", PortDir::Out, we_w),
            ("addr", PortDir::Out, aw),
            ("wrdata", PortDir::Out, dw),
            ("rddata", PortDir::In, dw),
        ] {
            ports.insert(format!("bram_{sig}_{ch}"), BdPort::sized(dir, w));
        }
    }
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} (\n  {}\n);\n", decls.join(",\n  "));
    let _ = writeln!(sv, "  assign bram_clk_a = s_axi_aclk; assign bram_rst_a = ~s_axi_aresetn;");
    if !single {
        let _ = writeln!(sv, "  assign bram_clk_b = s_axi_aclk; assign bram_rst_b = ~s_axi_aresetn; assign bram_en_b = 1'b0; assign bram_we_b = 0; assign bram_addr_b = 0; assign bram_wrdata_b = 0;");
    }
    let _ = writeln!(sv, "  reg w_act = 0, bv = 0, r_act = 0, rv = 0, rd_wait = 0; reg [{}:0] w_a = 0, r_a = 0;", aw - 1);
    let _ = writeln!(sv, "  reg [7:0] w_len = 0, r_len = 0;");
    let inc = we_w;
    let _ = writeln!(sv, "  assign s_axi_awready = ~w_act & ~bv & ~r_act;");
    let _ = writeln!(sv, "  assign s_axi_wready = w_act;");
    let _ = writeln!(sv, "  assign s_axi_bvalid = bv; assign s_axi_bresp = 2'b00;");
    let _ = writeln!(sv, "  assign s_axi_arready = ~r_act & ~w_act & ~rv;");
    let _ = writeln!(sv, "  assign s_axi_rvalid = rv; assign s_axi_rdata = bram_rddata_a; assign s_axi_rresp = 2'b00;");
    if !is_lite {
        let _ = writeln!(sv, "  assign s_axi_rlast = (r_len == 0);");
        if cfg.id_w > 0 {
            let _ = writeln!(sv, "  reg [{}:0] bid_r = 0, rid_r = 0; assign s_axi_bid = bid_r; assign s_axi_rid = rid_r;", cfg.id_w - 1);
        }
    }
    let _ = writeln!(sv, "  wire w_hs = w_act & s_axi_wvalid;");
    let _ = writeln!(sv, "  assign bram_en_a = w_hs | (r_act & ~rv);");
    let _ = writeln!(sv, "  assign bram_we_a = w_hs ? s_axi_wstrb : {we_w}'d0;");
    let _ = writeln!(sv, "  assign bram_addr_a = w_hs ? w_a : r_a;");
    let _ = writeln!(sv, "  assign bram_wrdata_a = s_axi_wdata;");
    let _ = writeln!(sv, "  always @(posedge s_axi_aclk) begin");
    if !is_lite && cfg.id_w > 0 {
        let _ = writeln!(sv, "    if (!s_axi_aresetn) begin w_act <= 0; bv <= 0; r_act <= 0; rv <= 0; rd_wait <= 0; w_a <= 0; r_a <= 0; w_len <= 0; r_len <= 0; bid_r <= 0; rid_r <= 0; end");
    } else {
        let _ = writeln!(sv, "    if (!s_axi_aresetn) begin w_act <= 0; bv <= 0; r_act <= 0; rv <= 0; rd_wait <= 0; w_a <= 0; r_a <= 0; w_len <= 0; r_len <= 0; end");
    }
    let _ = writeln!(sv, "    else begin");
    if !is_lite && cfg.id_w > 0 {
        let _ = writeln!(sv, "      if (s_axi_awvalid && s_axi_awready) begin w_act <= 1'b1; w_a <= s_axi_awaddr; w_len <= s_axi_awlen; bid_r <= s_axi_awid; end");
    } else {
        let _ = writeln!(sv, "      if (s_axi_awvalid && s_axi_awready) begin w_act <= 1'b1; w_a <= s_axi_awaddr; w_len <= {}; end", if is_lite { "8'd0" } else { "s_axi_awlen" });
    }
    let _ = writeln!(sv, "      else if (w_hs) begin w_a <= w_a + {inc}; if (w_len == 0) begin w_act <= 0; bv <= 1'b1; end else w_len <= w_len - 1; end");
    let _ = writeln!(sv, "      if (bv && s_axi_bready) bv <= 1'b0;");
    if !is_lite && cfg.id_w > 0 {
        let _ = writeln!(sv, "      if (s_axi_arvalid && s_axi_arready) begin r_act <= 1'b1; r_a <= s_axi_araddr; r_len <= s_axi_arlen; rid_r <= s_axi_arid; rd_wait <= 1'b1; end");
    } else {
        let _ = writeln!(sv, "      if (s_axi_arvalid && s_axi_arready) begin r_act <= 1'b1; r_a <= s_axi_araddr; r_len <= {}; rd_wait <= 1'b1; end", if is_lite { "8'd0" } else { "s_axi_arlen" });
    }
    let _ = writeln!(sv, "      else if (rd_wait) begin rd_wait <= 0; rv <= 1'b1; end");
    let _ = writeln!(sv, "      else if (rv && s_axi_rready) begin rv <= 0; if (r_len == 0) r_act <= 0; else begin r_a <= r_a + {inc}; r_len <= r_len - 1; rd_wait <= 1'b1; end end");
    let _ = writeln!(sv, "    end\n  end\nendmodule\n");
    Ok((sv, ports, String::new()))
}

fn emit_axi_timer(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let w = comp.param_u64("C_COUNT_WIDTH", 32).clamp(8, 32) as u32;
    let mut ports = BTreeMap::new();
    add_axil_ports(&mut ports, "s_axi", 5, 32);
    for (n, dir) in [
        ("capturetrig0", PortDir::In),
        ("capturetrig1", PortDir::In),
        ("freeze", PortDir::In),
        ("generateout0", PortDir::Out),
        ("generateout1", PortDir::Out),
        ("pwm0", PortDir::Out),
        ("interrupt", PortDir::Out),
    ] {
        ports.insert(n.into(), BdPort::sized(dir, 1));
    }
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let sv = format!(
        "module {mod_name} (\n  {}\n);\n\
         \x20 reg aw_seen = 0, w_seen = 0, bv = 0, arr = 0, rv = 0; reg [4:0] aw_a = 0; reg [31:0] w_d = 0, rd_d = 0;\n\
         \x20 reg [11:0] tcsr0 = 0, tcsr1 = 0;\n\
         \x20 reg [{wm1}:0] tlr0 = 0, tlr1 = 0, tcr0 = 0, tcr1 = 0;\n\
         \x20 reg out0 = 0, out1 = 0, tint0 = 0, tint1 = 0;\n\
         \x20 assign s_axi_awready = ~aw_seen & ~bv; assign s_axi_wready = ~w_seen & ~bv; assign s_axi_bvalid = bv; assign s_axi_bresp = 2'b00;\n\
         \x20 assign s_axi_arready = arr; assign s_axi_rvalid = rv; assign s_axi_rdata = rd_d; assign s_axi_rresp = 2'b00;\n\
         \x20 assign generateout0 = out0; assign generateout1 = out1; assign pwm0 = out0 & ~out1;\n\
         \x20 assign interrupt = (tcsr0[6] & tint0) | (tcsr1[6] & tint1);\n\
         \x20 always @(posedge s_axi_aclk) begin\n\
         \x20   if (!s_axi_aresetn) begin\n\
         \x20     aw_seen <= 0; w_seen <= 0; bv <= 0; arr <= 0; rv <= 0; aw_a <= 0; w_d <= 0; tcsr0 <= 0; tcsr1 <= 0; tlr0 <= 0; tlr1 <= 0; tcr0 <= 0; tcr1 <= 0;\n\
         \x20     out0 <= 0; out1 <= 0; tint0 <= 0; tint1 <= 0; rd_d <= 0;\n\
         \x20   end else begin\n\
         \x20     if (tcsr0[7] && !freeze) begin\n\
         \x20       if (tcsr0[1]) begin if (tcr0 == 0) begin tint0 <= 1; out0 <= ~out0; tcr0 <= tcsr0[4] ? tlr0 : tcr0; end else tcr0 <= tcr0 - 1; end\n\
         \x20       else begin if (&tcr0) begin tint0 <= 1; out0 <= ~out0; tcr0 <= tcsr0[4] ? tlr0 : tcr0; end else tcr0 <= tcr0 + 1; end\n\
         \x20     end\n\
         \x20     if (tcsr1[7] && !freeze) begin\n\
         \x20       if (tcsr1[1]) begin if (tcr1 == 0) begin tint1 <= 1; out1 <= ~out1; tcr1 <= tcsr1[4] ? tlr1 : tcr1; end else tcr1 <= tcr1 - 1; end\n\
         \x20       else begin if (&tcr1) begin tint1 <= 1; out1 <= ~out1; tcr1 <= tcsr1[4] ? tlr1 : tcr1; end else tcr1 <= tcr1 + 1; end\n\
         \x20     end\n\
         \x20     if (s_axi_awvalid && s_axi_awready) begin aw_seen <= 1'b1; aw_a <= s_axi_awaddr; end\n\
         \x20     if (s_axi_wvalid && s_axi_wready) begin w_seen <= 1'b1; w_d <= s_axi_wdata; end\n\
         \x20     if (aw_seen && w_seen && ~bv) begin\n\
         \x20       aw_seen <= 1'b0; w_seen <= 1'b0; bv <= 1'b1;\n\
         \x20       case (aw_a[4:2])\n\
         \x20         3'd0: begin tcsr0 <= w_d[11:0]; if (w_d[5]) tcr0 <= tlr0; if (w_d[8]) tint0 <= 0; end\n\
         \x20         3'd1: tlr0 <= w_d[{wm1}:0];\n\
         \x20         3'd4: begin tcsr1 <= w_d[11:0]; if (w_d[5]) tcr1 <= tlr1; if (w_d[8]) tint1 <= 0; end\n\
         \x20         3'd5: tlr1 <= w_d[{wm1}:0];\n\
         \x20         default: ;\n\
         \x20       endcase\n\
         \x20     end else if (bv && s_axi_bready) bv <= 1'b0;\n\
         \x20     arr <= (~arr && s_axi_arvalid && ~rv);\n\
         \x20     if (~arr && s_axi_arvalid && ~rv) begin\n\
         \x20       rv <= 1'b1;\n\
         \x20       case (s_axi_araddr[4:2])\n\
         \x20         3'd0: rd_d <= {{20'd0, tcsr0}};\n\
         \x20         3'd1: rd_d <= tlr0;\n\
         \x20         3'd2: rd_d <= tcr0;\n\
         \x20         3'd4: rd_d <= {{20'd0, tcsr1}};\n\
         \x20         3'd5: rd_d <= tlr1;\n\
         \x20         3'd6: rd_d <= tcr1;\n\
         \x20         default: rd_d <= 32'd0;\n\
         \x20       endcase\n\
         \x20     end else if (rv && s_axi_rready) rv <= 1'b0;\n\
         \x20   end\n\
         \x20 end\n\
         endmodule\n",
        decls.join(",\n  "),
        wm1 = w - 1
    );
    Ok((sv, ports, String::new()))
}

fn emit_axi_dma(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let has_mm2s = comp.param_bool("c_include_mm2s", true);
    let has_s2mm = comp.param_bool("c_include_s2mm", true);
    let dw_m = comp.param_u64("c_m_axi_mm2s_data_width", 32) as u32;
    let dw_s = comp.param_u64("c_m_axi_s2mm_data_width", 32) as u32;
    let st_m = comp.param_u64("c_m_axis_mm2s_tdata_width", 32) as u32;
    let st_s = comp.param_u64("c_s_axis_s2mm_tdata_width", 32) as u32;

    let mut ports = BTreeMap::new();
    add_axil_ports(&mut ports, "s_axi_lite", 10, 32);
    ports.insert("axi_resetn".into(), BdPort::sized(PortDir::In, 1));

    if has_mm2s {
        ports.insert("m_axi_mm2s_aclk".into(), BdPort::sized(PortDir::In, 1));
        ports.insert("mm2s_introut".into(), BdPort::sized(PortDir::Out, 1));
        let cfg = axi_cfg_for_endpoint(comp, "M_AXI_MM2S");
        for (sig, w, m_out) in cfg.signals() {
            ports.insert(cfg.pin(sig), BdPort::sized(if m_out { PortDir::Out } else { PortDir::In }, w));
        }
        for (n, dir, w) in [
            ("m_axis_mm2s_tvalid", PortDir::Out, 1),
            ("m_axis_mm2s_tready", PortDir::In, 1),
            ("m_axis_mm2s_tdata", PortDir::Out, st_m),
            ("m_axis_mm2s_tkeep", PortDir::Out, (st_m / 8).max(1)),
            ("m_axis_mm2s_tlast", PortDir::Out, 1),
        ] {
            ports.insert(n.into(), BdPort::sized(dir, w));
        }
    }
    if has_s2mm {
        ports.insert("m_axi_s2mm_aclk".into(), BdPort::sized(PortDir::In, 1));
        ports.insert("s2mm_introut".into(), BdPort::sized(PortDir::Out, 1));
        let cfg = axi_cfg_for_endpoint(comp, "M_AXI_S2MM");
        for (sig, w, m_out) in cfg.signals() {
            ports.insert(cfg.pin(sig), BdPort::sized(if m_out { PortDir::Out } else { PortDir::In }, w));
        }
        for (n, dir, w) in [
            ("s_axis_s2mm_tvalid", PortDir::In, 1),
            ("s_axis_s2mm_tready", PortDir::Out, 1),
            ("s_axis_s2mm_tdata", PortDir::In, st_s),
            ("s_axis_s2mm_tkeep", PortDir::In, (st_s / 8).max(1)),
            ("s_axis_s2mm_tlast", PortDir::In, 1),
        ] {
            ports.insert(n.into(), BdPort::sized(dir, w));
        }
    }

    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let mut sv = format!("module {mod_name} (\n  {}\n);\n", decls.join(",\n  "));
    let _ = writeln!(sv, "  reg aw_seen = 0, w_seen = 0, bv = 0, arr = 0, rv = 0; reg [9:0] aw_a = 0; reg [31:0] w_d = 0, rd_d = 0;");
    let _ = writeln!(sv, "  reg [31:0] mm_cr = 0, mm_sr = 32'h1, mm_sa = 0, mm_len = 0;");
    let _ = writeln!(sv, "  reg [31:0] sm_cr = 0, sm_sr = 32'h1, sm_da = 0, sm_len = 0;");
    let _ = writeln!(sv, "  assign s_axi_lite_awready = ~aw_seen & ~bv; assign s_axi_lite_wready = ~w_seen & ~bv; assign s_axi_lite_bvalid = bv; assign s_axi_lite_bresp = 2'b00;");
    let _ = writeln!(sv, "  assign s_axi_lite_arready = arr; assign s_axi_lite_rvalid = rv; assign s_axi_lite_rdata = rd_d; assign s_axi_lite_rresp = 2'b00;");

    if has_mm2s {
        let _ = writeln!(sv, "  reg mm_busy = 0, mm_ar = 0, mm_tv = 0, mm_tl = 0; reg [31:0] mm_rem = 0, mm_cur = 0; reg [{}:0] mm_td = 0;", st_m - 1);
        let _ = writeln!(sv, "  assign m_axi_mm2s_awvalid = 0; assign m_axi_mm2s_awaddr = 0; assign m_axi_mm2s_awprot = 0; assign m_axi_mm2s_awlen = 0; assign m_axi_mm2s_awsize = 3'd2; assign m_axi_mm2s_awburst = 2'b01; assign m_axi_mm2s_awlock = 0; assign m_axi_mm2s_awcache = 0; assign m_axi_mm2s_awqos = 0; assign m_axi_mm2s_awid = 0;");
        let _ = writeln!(sv, "  assign m_axi_mm2s_wvalid = 0; assign m_axi_mm2s_wdata = 0; assign m_axi_mm2s_wstrb = 0; assign m_axi_mm2s_wlast = 0; assign m_axi_mm2s_bready = 1'b1;");
        let _ = writeln!(sv, "  assign m_axi_mm2s_arvalid = mm_ar; assign m_axi_mm2s_araddr = mm_cur; assign m_axi_mm2s_arprot = 3'd0; assign m_axi_mm2s_arlen = 8'd0; assign m_axi_mm2s_arsize = 3'd2; assign m_axi_mm2s_arburst = 2'b01; assign m_axi_mm2s_arlock = 0; assign m_axi_mm2s_arcache = 4'b0011; assign m_axi_mm2s_arqos = 0; assign m_axi_mm2s_arid = 0;");
        let _ = writeln!(sv, "  assign m_axi_mm2s_rready = ~mm_tv | m_axis_mm2s_tready;");
        let _ = writeln!(sv, "  assign m_axis_mm2s_tvalid = mm_tv; assign m_axis_mm2s_tdata = mm_td; assign m_axis_mm2s_tkeep = {{{}{{1'b1}}}}; assign m_axis_mm2s_tlast = mm_tl; assign mm2s_introut = mm_sr[12] & mm_cr[12];", (st_m / 8).max(1));
        let step_m = (dw_m / 8).max(4);
        let _ = writeln!(sv, "  always @(posedge s_axi_lite_aclk) if (!axi_resetn) begin mm_busy <= 0; mm_ar <= 0; mm_tv <= 0; mm_tl <= 0; mm_rem <= 0; mm_cur <= 0; mm_td <= 0; end else begin");
        let _ = writeln!(sv, "    if (!mm_busy && mm_cr[0] && mm_len != 0 && !mm_sr[1]) begin mm_busy <= 1; mm_cur <= mm_sa; mm_rem <= mm_len; mm_ar <= 1; end");
        let _ = writeln!(sv, "    if (mm_ar && m_axi_mm2s_arready) mm_ar <= 0;");
        let _ = writeln!(sv, "    if (m_axi_mm2s_rvalid && m_axi_mm2s_rready) begin mm_tv <= 1; mm_td <= m_axi_mm2s_rdata[{}:0]; mm_tl <= (mm_rem <= {step_m}); if (mm_rem <= {step_m}) mm_rem <= 0; else begin mm_rem <= mm_rem - {step_m}; mm_cur <= mm_cur + {step_m}; end end", st_m.min(dw_m) - 1);
        let _ = writeln!(sv, "    else if (mm_tv && m_axis_mm2s_tready) begin mm_tv <= 0; if (mm_rem == 0) mm_busy <= 0; else mm_ar <= 1; end");
        let _ = writeln!(sv, "  end");
    }
    if has_s2mm {
        let _ = writeln!(sv, "  reg sm_busy = 0, sm_aw = 0, sm_w = 0, sm_b = 0; reg [31:0] sm_rem = 0, sm_cur = 0; reg [{}:0] sm_wd = 0;", dw_s - 1);
        let _ = writeln!(sv, "  assign m_axi_s2mm_arvalid = 0; assign m_axi_s2mm_araddr = 0; assign m_axi_s2mm_arprot = 0; assign m_axi_s2mm_arlen = 0; assign m_axi_s2mm_arsize = 3'd2; assign m_axi_s2mm_arburst = 2'b01; assign m_axi_s2mm_arlock = 0; assign m_axi_s2mm_arcache = 0; assign m_axi_s2mm_arqos = 0; assign m_axi_s2mm_arid = 0; assign m_axi_s2mm_rready = 1'b1;");
        let _ = writeln!(sv, "  assign m_axi_s2mm_awvalid = sm_aw; assign m_axi_s2mm_awaddr = sm_cur; assign m_axi_s2mm_awprot = 3'd0; assign m_axi_s2mm_awlen = 8'd0; assign m_axi_s2mm_awsize = 3'd2; assign m_axi_s2mm_awburst = 2'b01; assign m_axi_s2mm_awlock = 0; assign m_axi_s2mm_awcache = 4'b0011; assign m_axi_s2mm_awqos = 0; assign m_axi_s2mm_awid = 0;");
        let _ = writeln!(sv, "  assign m_axi_s2mm_wvalid = sm_w; assign m_axi_s2mm_wdata = sm_wd; assign m_axi_s2mm_wstrb = {{{}{{1'b1}}}}; assign m_axi_s2mm_wlast = 1'b1; assign m_axi_s2mm_bready = 1'b1;", (dw_s / 8).max(1));
        let _ = writeln!(sv, "  assign s_axis_s2mm_tready = sm_busy & ~sm_aw & ~sm_w & ~sm_b; assign s2mm_introut = sm_sr[12] & sm_cr[12];");
        let step_s = (dw_s / 8).max(4);
        let _ = writeln!(sv, "  always @(posedge s_axi_lite_aclk) if (!axi_resetn) begin sm_busy <= 0; sm_aw <= 0; sm_w <= 0; sm_b <= 0; sm_rem <= 0; sm_cur <= 0; sm_wd <= 0; end else begin");
        let _ = writeln!(sv, "    if (!sm_busy && sm_cr[0] && sm_len != 0 && !sm_sr[1]) begin sm_busy <= 1; sm_cur <= sm_da; sm_rem <= sm_len; end");
        let _ = writeln!(sv, "    if (s_axis_s2mm_tvalid && s_axis_s2mm_tready) begin sm_aw <= 1; sm_w <= 1; sm_wd <= s_axis_s2mm_tdata[{}:0]; if (sm_rem <= {step_s} || s_axis_s2mm_tlast) sm_rem <= 0; else sm_rem <= sm_rem - {step_s}; end", st_s.min(dw_s) - 1);
        let _ = writeln!(sv, "    if (sm_aw && m_axi_s2mm_awready) sm_aw <= 0;");
        let _ = writeln!(sv, "    if (sm_w && m_axi_s2mm_wready) begin sm_w <= 0; sm_b <= 1; end");
        let _ = writeln!(sv, "    if (sm_b && m_axi_s2mm_bvalid) begin sm_b <= 0; if (sm_rem == 0) sm_busy <= 0; else sm_cur <= sm_cur + {step_s}; end");
        let _ = writeln!(sv, "  end");
    }

    let _ = writeln!(sv, "  always @(posedge s_axi_lite_aclk) if (!axi_resetn) begin");
    let _ = writeln!(sv, "    aw_seen <= 0; w_seen <= 0; bv <= 0; arr <= 0; rv <= 0; aw_a <= 0; w_d <= 0; mm_cr <= 0; mm_sr <= 32'h1; mm_sa <= 0; mm_len <= 0; sm_cr <= 0; sm_sr <= 32'h1; sm_da <= 0; sm_len <= 0; rd_d <= 0;");
    let _ = writeln!(sv, "  end else begin");
    let _ = writeln!(sv, "    if (s_axi_lite_awvalid && s_axi_lite_awready) begin aw_seen <= 1; aw_a <= s_axi_lite_awaddr; end");
    let _ = writeln!(sv, "    if (s_axi_lite_wvalid && s_axi_lite_wready) begin w_seen <= 1; w_d <= s_axi_lite_wdata; end");
    let _ = writeln!(sv, "    if (aw_seen && w_seen && ~bv) begin aw_seen <= 0; w_seen <= 0; bv <= 1; case (aw_a[7:2]) 6'h00: mm_cr <= w_d; 6'h01: mm_sr <= mm_sr & ~w_d; 6'h06: mm_sa <= w_d; 6'h0A: begin mm_len <= w_d; mm_sr <= 32'h1002; end 6'h0C: sm_cr <= w_d; 6'h0D: sm_sr <= sm_sr & ~w_d; 6'h12: sm_da <= w_d; 6'h16: begin sm_len <= w_d; sm_sr <= 32'h1002; end default: ; endcase end else if (bv && s_axi_lite_bready) bv <= 0;");
    let _ = writeln!(sv, "    arr <= (~arr && s_axi_lite_arvalid && ~rv);");
    let _ = writeln!(sv, "    if (~arr && s_axi_lite_arvalid && ~rv) begin rv <= 1; case (s_axi_lite_araddr[7:2]) 6'h00: rd_d <= mm_cr; 6'h01: rd_d <= mm_sr; 6'h06: rd_d <= mm_sa; 6'h0A: rd_d <= mm_len; 6'h0C: rd_d <= sm_cr; 6'h0D: rd_d <= sm_sr; 6'h12: rd_d <= sm_da; 6'h16: rd_d <= sm_len; default: rd_d <= 0; endcase end else if (rv && s_axi_lite_rready) rv <= 0;");
    let _ = writeln!(sv, "  end\nendmodule\n");
    Ok((sv, ports, String::new()))
}

fn emit_util_vector_logic(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let w = comp.param_u64("C_SIZE", 1).max(1) as u32;
    let op = comp.param_str("C_OPERATION").unwrap_or("and").trim().to_ascii_lowercase();
    let is_not = op == "not";
    let mut ports: BTreeMap<String, BdPort> = BTreeMap::new();
    ports.insert("Op1".into(), BdPort::sized(PortDir::In, w));
    if !is_not {
        ports.insert("Op2".into(), BdPort::sized(PortDir::In, w));
    }
    ports.insert("Res".into(), BdPort::sized(PortDir::Out, w));
    let expr = match op.as_str() {
        "not" => "~Op1",
        "or" => "Op1 | Op2",
        "xor" => "Op1 ^ Op2",
        "nand" => "~(Op1 & Op2)",
        "nor" => "~(Op1 | Op2)",
        "xnor" => "~(Op1 ^ Op2)",
        _ => "Op1 & Op2",
    };
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let sv = format!("module {mod_name} ({});\n  assign Res = {expr};\nendmodule\n", decls.join(", "));
    Ok((sv, ports, String::new()))
}

fn emit_util_reduced_logic(comp: &BdComp, mod_name: &str) -> Result<(String, BTreeMap<String, BdPort>, String), String> {
    let w = comp.param_u64("C_SIZE", 8).max(1) as u32;
    let op = comp.param_str("C_OPERATION").unwrap_or("and").trim().to_ascii_lowercase();
    let mut ports: BTreeMap<String, BdPort> = BTreeMap::new();
    ports.insert("Op1".into(), BdPort::sized(PortDir::In, w));
    ports.insert("Res".into(), BdPort::sized(PortDir::Out, 1));
    let expr = match op.as_str() {
        "or" => "|Op1",
        "xor" => "^Op1",
        "nand" => "~&Op1",
        "nor" => "~|Op1",
        "xnor" => "~^Op1",
        _ => "&Op1",
    };
    let decls: Vec<String> = ports.iter().map(|(n, p)| p.decl(n)).collect();
    let sv = format!("module {mod_name} ({});\n  assign Res = {expr};\nendmodule\n", decls.join(", "));
    Ok((sv, ports, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_zynq_bd_and_synthesizes_to_ps7_plus_logic() {
        let bd = r#"{
          "design": {
            "design_info": { "name": "design_1", "device": "xc7z020clg484-1" },
            "interface_ports": {
              "DDR": { "mode": "Master", "vlnv_bus_definition": "xilinx.com:interface:ddrx:1.0" },
              "FIXED_IO": { "mode": "Master", "vlnv_bus_definition": "xilinx.com:display_processing_system7:fixedio:1.0" },
              "leds_4bits": { "mode": "Master", "vlnv_bus_definition": "xilinx.com:interface:gpio:1.0" }
            },
            "ports": { "btn": { "direction": "I" } },
            "components": {
              "ps7_0": {
                "vlnv": "xilinx.com:ip:processing_system7:5.5",
                "xci_name": "design_1_ps7_0_0",
                "parameters": { "PCW_EN_CLK0_PORT": { "value": "1" }, "PCW_EN_RST0_PORT": { "value": "1" } },
                "interface_ports": {
                  "DDR": { "mode": "Master", "vlnv": "xilinx.com:interface:ddrx:1.0" },
                  "FIXED_IO": { "mode": "Master", "vlnv": "xilinx.com:display_processing_system7:fixedio:1.0" },
                  "M_AXI_GP0": { "mode": "Master", "vlnv": "xilinx.com:interface:aximm:1.0" }
                }
              },
              "rst_0": {
                "vlnv": "xilinx.com:ip:proc_sys_reset:5.0",
                "xci_name": "design_1_rst_0_0",
                "parameters": {}
              },
              "axi_ic_0": {
                "vlnv": "xilinx.com:ip:axi_interconnect:2.1",
                "xci_name": "design_1_axi_ic_0_0",
                "parameters": { "NUM_SI": { "value": "1" }, "NUM_MI": { "value": "1" } },
                "interface_ports": {
                  "S00_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI3" }, "ID_WIDTH": { "value": "12" } } },
                  "M00_AXI": { "mode": "Master", "vlnv": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI4LITE" } } }
                }
              },
              "gpio_0": {
                "vlnv": "xilinx.com:ip:axi_gpio:2.0",
                "xci_name": "design_1_gpio_0_0",
                "parameters": { "C_GPIO_WIDTH": { "value": "4" }, "C_ALL_OUTPUTS": { "value": "1" } },
                "interface_ports": {
                  "S_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0" },
                  "GPIO": { "mode": "Master", "vlnv": "xilinx.com:interface:gpio:1.0" }
                }
              },
              "inv_0": {
                "vlnv": "xilinx.com:ip:util_vector_logic:2.0",
                "xci_name": "design_1_inv_0_0",
                "parameters": { "C_OPERATION": { "value": "not" }, "C_SIZE": { "value": "1" } }
              },
              "c_0": {
                "vlnv": "xilinx.com:ip:xlconstant:1.1",
                "xci_name": "design_1_c_0_0",
                "parameters": { "CONST_WIDTH": { "value": "1" }, "CONST_VAL": { "value": "1" } }
              }
            },
            "nets": {
              "clk0": { "ports": ["ps7_0/FCLK_CLK0", "ps7_0/M_AXI_GP0_ACLK", "rst_0/slowest_sync_clk", "axi_ic_0/ACLK", "axi_ic_0/S00_ACLK", "axi_ic_0/M00_ACLK", "gpio_0/s_axi_aclk"] },
              "rst0": { "ports": ["ps7_0/FCLK_RESET0_N", "rst_0/ext_reset_in"] },
              "ic_rst": { "ports": ["rst_0/interconnect_aresetn", "axi_ic_0/ARESETN", "axi_ic_0/S00_ARESETN", "axi_ic_0/M00_ARESETN"] },
              "per_rst": { "ports": ["rst_0/peripheral_aresetn", "gpio_0/s_axi_aresetn"] },
              "btn_in": { "ports": ["btn", "inv_0/Op1"] },
              "btn_n": { "ports": ["inv_0/Res", "rst_0/aux_reset_in"] },
              "one": { "ports": ["c_0/dout", "rst_0/dcm_locked"] }
            },
            "interface_nets": {
              "DDR_n": { "interface_ports": ["DDR", "ps7_0/DDR"] },
              "FIO_n": { "interface_ports": ["FIXED_IO", "ps7_0/FIXED_IO"] },
              "GP0_n": { "interface_ports": ["ps7_0/M_AXI_GP0", "axi_ic_0/S00_AXI"] },
              "GPIO_s": { "interface_ports": ["axi_ic_0/M00_AXI", "gpio_0/S_AXI"] },
              "LEDS_n": { "interface_ports": ["leds_4bits", "gpio_0/GPIO"] }
            },
            "addressing": {
              "/ps7_0": { "address_spaces": { "Data": { "segments": {
                "SEG_gpio_0": { "address_block": "/gpio_0/S_AXI/Reg", "offset": "0x41200000", "range": "64K" }
              }}}}
            }
          }
        }"#;
        let built = from_bd(bd, "design_1.bd", Some("xc7z020clg484-1")).unwrap();
        assert_eq!(built.module, "design_1");
        assert!(built.sv.contains("PS7 u_ps7"), "{}", built.sv);
        assert!(built.sv.contains("32'h41200000"), "{}", built.sv);
        assert!(generated_for("d.gen/sources_1/bd/design_1/synth/design_1.v", &built));
        assert!(!generated_for("d.srcs/sources_1/imports/hdl/design_1_wrapper.v", &built));

        helion_sv::v2::set_hard(true);
        let s = helion_sv::synth_sv_v2(&built.sv, "design_1.sv", Some("design_1"))
            .unwrap_or_else(|e| panic!("{e}\n{}", built.sv));
        let has_ps7 = s.design.cells.iter().any(|c| matches!(c.kind, helion_ir::CellKind::BlackBox { module } if helion_ir::resolve(module) == "PS7"));
        assert!(has_ps7, "expected PS7 cell in BD synthesis");
    }

    #[test]
    fn parses_legacy_xml_bd_and_peripherals() {
        let xml = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<bd:repository xmlns:bd=\"http://www.xilinx.com/bd\" bd:top=\"sys_top\">
  <spirit:component xmlns:spirit=\"http://www.spiritconsortium.org/XMLSchema/SPIRIT/1685-2009\">
    <spirit:name>sys_top</spirit:name>
    <spirit:busInterfaces>
      <spirit:busInterface><spirit:name>uart</spirit:name><spirit:master/></spirit:busInterface>
    </spirit:busInterfaces>
    <spirit:model><spirit:ports>
      <spirit:port><spirit:name>clk</spirit:name><spirit:wire><spirit:direction>in</spirit:direction></spirit:wire></spirit:port>
      <spirit:port><spirit:name>rstn</spirit:name><spirit:wire><spirit:direction>in</spirit:direction></spirit:wire></spirit:port>
      <spirit:port><spirit:name>pwm</spirit:name><spirit:wire><spirit:direction>out</spirit:direction></spirit:wire></spirit:port>
    </spirit:ports></spirit:model>
    <spirit:addressSpaces><spirit:addressSpace><spirit:name>Data</spirit:name><spirit:segments>
      <spirit:segment><spirit:displayName>/uart_0/S_AXI/Reg</spirit:displayName><spirit:addressOffset>0x40600000</spirit:addressOffset><spirit:range>64K</spirit:range></spirit:segment>
      <spirit:segment><spirit:displayName>/timer_0/S_AXI/Reg</spirit:displayName><spirit:addressOffset>0x41C00000</spirit:addressOffset><spirit:range>64K</spirit:range></spirit:segment>
    </spirit:segments></spirit:addressSpace></spirit:addressSpaces>
  </spirit:component>
  <spirit:design>
    <spirit:componentInstances>
      <spirit:componentInstance><spirit:instanceName>uart_0</spirit:instanceName><spirit:componentRef spirit:vendor=\"xilinx.com\" spirit:library=\"ip\" spirit:name=\"axi_uartlite\" spirit:version=\"2.0\"/></spirit:componentInstance>
      <spirit:componentInstance><spirit:instanceName>timer_0</spirit:instanceName><spirit:componentRef spirit:vendor=\"xilinx.com\" spirit:library=\"ip\" spirit:name=\"axi_timer\" spirit:version=\"2.0\"/></spirit:componentInstance>
      <spirit:componentInstance><spirit:instanceName>ic_0</spirit:instanceName><spirit:componentRef spirit:vendor=\"xilinx.com\" spirit:library=\"ip\" spirit:name=\"smartconnect\" spirit:version=\"1.0\"/>
        <spirit:configurableElementValues>
          <spirit:configurableElementValue spirit:referenceId=\"NUM_SI\">1</spirit:configurableElementValue>
          <spirit:configurableElementValue spirit:referenceId=\"NUM_MI\">2</spirit:configurableElementValue>
        </spirit:configurableElementValues>
      </spirit:componentInstance>
    </spirit:componentInstances>
    <spirit:interconnections>
      <spirit:interconnection><spirit:name>m0</spirit:name><spirit:activeInterface spirit:componentRef=\"ic_0\" spirit:busRef=\"M00_AXI\"/><spirit:activeInterface spirit:componentRef=\"uart_0\" spirit:busRef=\"S_AXI\"/></spirit:interconnection>
      <spirit:interconnection><spirit:name>m1</spirit:name><spirit:activeInterface spirit:componentRef=\"ic_0\" spirit:busRef=\"M01_AXI\"/><spirit:activeInterface spirit:componentRef=\"timer_0\" spirit:busRef=\"S_AXI\"/></spirit:interconnection>
    </spirit:interconnections>
    <spirit:hierConnections>
      <spirit:hierConnection spirit:interfaceRef=\"uart/uart_0_UART\"><spirit:activeInterface spirit:componentRef=\"uart_0\" spirit:busRef=\"UART\"/></spirit:hierConnection>
    </spirit:hierConnections>
    <spirit:adHocConnections>
      <spirit:adHocConnection><spirit:name>c</spirit:name><spirit:externalPortReference spirit:portRef=\"clk\"/><spirit:internalPortReference spirit:componentRef=\"uart_0\" spirit:portRef=\"s_axi_aclk\"/><spirit:internalPortReference spirit:componentRef=\"timer_0\" spirit:portRef=\"s_axi_aclk\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"ACLK\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"S00_ACLK\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"M00_ACLK\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"M01_ACLK\"/></spirit:adHocConnection>
      <spirit:adHocConnection><spirit:name>r</spirit:name><spirit:externalPortReference spirit:portRef=\"rstn\"/><spirit:internalPortReference spirit:componentRef=\"uart_0\" spirit:portRef=\"s_axi_aresetn\"/><spirit:internalPortReference spirit:componentRef=\"timer_0\" spirit:portRef=\"s_axi_aresetn\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"ARESETN\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"S00_ARESETN\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"M00_ARESETN\"/><spirit:internalPortReference spirit:componentRef=\"ic_0\" spirit:portRef=\"M01_ARESETN\"/></spirit:adHocConnection>
      <spirit:adHocConnection><spirit:name>p</spirit:name><spirit:externalPortReference spirit:portRef=\"pwm\"/><spirit:internalPortReference spirit:componentRef=\"timer_0\" spirit:portRef=\"pwm0\"/></spirit:adHocConnection>
    </spirit:adHocConnections>
  </spirit:design>
</bd:repository>";
        let built = from_bd(xml, "sys_top.bd", None).unwrap();
        assert_eq!(built.module, "sys_top");
        assert!(built.sv.contains("uart_txd") && built.sv.contains("32'h41C00000"), "{}", built.sv);
        helion_sv::v2::set_hard(true);
        helion_sv::synth_sv_v2(&built.sv, "sys_top.sv", Some("sys_top"))
            .unwrap_or_else(|e| panic!("{e}\n{}", built.sv.lines().enumerate().map(|(i, l)| format!("{:3}: {l}", i + 1)).collect::<Vec<_>>().join("\n")));
    }

    #[test]
    fn axi_interconnect_multi_si_mi_decerr_and_bram_sim() {
        let bd = r#"{
          "design": {
            "design_info": { "name": "axi_sys", "device": "xc7z020clg484-1" },
            "ports": {
              "clk": { "direction": "I" },
              "rstn": { "direction": "I" },
              "leds": { "direction": "O", "left": "3", "right": "0" }
            },
            "interface_ports": {
              "S00_AXI": { "mode": "Slave", "vlnv_bus_definition": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI3" }, "ID_WIDTH": { "value": "4" }, "DATA_WIDTH": { "value": "32" }, "ADDR_WIDTH": { "value": "32" } } },
              "S01_AXI": { "mode": "Slave", "vlnv_bus_definition": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI4LITE" }, "DATA_WIDTH": { "value": "32" }, "ADDR_WIDTH": { "value": "32" } } }
            },
            "components": {
              "ic": {
                "vlnv": "xilinx.com:ip:axi_interconnect:2.1",
                "parameters": { "NUM_SI": { "value": "2" }, "NUM_MI": { "value": "2" } },
                "interface_ports": {
                  "S00_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI3" }, "ID_WIDTH": { "value": "4" } } },
                  "S01_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0", "parameters": { "PROTOCOL": { "value": "AXI4LITE" } } }
                }
              },
              "gpio": {
                "vlnv": "xilinx.com:ip:axi_gpio:2.0",
                "parameters": { "C_GPIO_WIDTH": { "value": "4" }, "C_ALL_OUTPUTS": { "value": "1" } },
                "interface_ports": { "S_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0" } }
              },
              "bram": {
                "vlnv": "xilinx.com:ip:axi_bram_ctrl:4.1",
                "parameters": { "PROTOCOL": { "value": "AXI4" }, "DATA_WIDTH": { "value": "32" }, "C_S_AXI_ADDR_WIDTH": { "value": "12" }, "ID_WIDTH": { "value": "4" } },
                "interface_ports": { "S_AXI": { "mode": "Slave", "vlnv": "xilinx.com:interface:aximm:1.0" } }
              },
              "mem": {
                "vlnv": "xilinx.com:ip:blk_mem_gen:8.4",
                "parameters": { "Memory_Type": { "value": "Single_Port_RAM" }, "Write_Width_A": { "value": "32" }, "Write_Depth_A": { "value": "16" }, "C_HAS_RSTA": { "value": "1" } }
              }
            },
            "nets": {
              "c": { "ports": ["clk", "ic/ACLK", "ic/S00_ACLK", "ic/S01_ACLK", "ic/M00_ACLK", "ic/M01_ACLK", "gpio/s_axi_aclk", "bram/s_axi_aclk"] },
              "r": { "ports": ["rstn", "ic/ARESETN", "ic/S00_ARESETN", "ic/S01_ARESETN", "ic/M00_ARESETN", "ic/M01_ARESETN", "gpio/s_axi_aresetn", "bram/s_axi_aresetn"] },
              "lo": { "ports": ["gpio/gpio_io_o", "leds"] }
            },
            "interface_nets": {
              "si0": { "interface_ports": ["S00_AXI", "ic/S00_AXI"] },
              "si1": { "interface_ports": ["S01_AXI", "ic/S01_AXI"] },
              "mi0": { "interface_ports": ["ic/M00_AXI", "gpio/S_AXI"] },
              "mi1": { "interface_ports": ["ic/M01_AXI", "bram/S_AXI"] },
              "br": { "interface_ports": ["bram/BRAM_PORTA", "mem/BRAM_PORTA"] }
            },
            "addressing": {
              "/": { "address_spaces": { "Data": { "segments": {
                "SEG_gpio": { "address_block": "/gpio/S_AXI/Reg", "offset": "0x41200000", "range": "64K" },
                "SEG_bram": { "address_block": "/bram/S_AXI/Mem0", "offset": "0x42000000", "range": "4K" }
              }}}}
            }
          }
        }"#;
        let built = from_bd(bd, "axi_sys.bd", None).unwrap();
        helion_sv::v2::set_hard(false);
        let mut d = helion_sv::synth_sv_v2(&built.sv, "axi_sys.sv", Some("axi_sys")).unwrap().design;
        let out_iobs: Vec<(String, String, helion_ir::Spur)> = d
            .cells
            .iter()
            .filter(|c| matches!(c.kind, helion_ir::CellKind::IobOut))
            .filter_map(|c| {
                Some((
                    c.attrs.get("PORT")?.to_string(),
                    c.attrs.get("BIT")?.to_string(),
                    c.name,
                ))
            })
            .collect();
        let mut out_bits: HashMap<String, Vec<(String, helion_ir::Spur)>> = HashMap::new();
        for (p, b, cname) in out_iobs {
            out_bits.entry(p).or_default().push((b, cname));
        }
        let nets: HashSet<String> = d.nets.iter().map(|n| helion_ir::resolve(n.name).to_string()).collect();
        let mut ports = Vec::new();
        let orig_ports = std::mem::take(&mut d.ports);
        for p in orig_ports {
            let nm = helion_ir::resolve(p.name).to_string();
            if p.dir == helion_ir::PortDir::Out {
                if let Some(obs) = out_bits.get(&nm).filter(|v| v.len() > 1) {
                    let pad_pin = helion_ir::intern("PAD");
                    for (b, cname) in obs {
                        for n in &mut d.nets {
                            n.endpoints.retain(|e| !(e.cell == *cname && e.pin == pad_pin));
                        }
                        let bnm = format!("{nm}_{b}");
                        d.connect(&bnm, helion_ir::resolve(*cname), "PAD");
                        ports.push(helion_ir::Port { name: helion_ir::intern(&bnm), dir: p.dir, attrs: p.attrs.clone() });
                    }
                } else {
                    ports.push(p);
                }
            } else {
                let bits: Vec<String> = (0..64).map(|i| format!("{nm}_{i}")).filter(|b| nets.contains(b)).collect();
                if bits.is_empty() {
                    ports.push(p);
                } else {
                    for b in bits {
                        ports.push(helion_ir::Port { name: helion_ir::intern(&b), dir: p.dir, attrs: p.attrs.clone() });
                    }
                }
            }
        }
        d.ports = ports;
        let mut sim = helion_sim::Sim::new(&d);
        let set = |sim: &mut helion_sim::Sim, n: &str, w: u32, v: u64| {
            if w == 1 {
                let _ = sim.drive_input(n, (v & 1) == 1);
            } else {
                for i in 0..w {
                    let _ = sim.drive_input(&format!("{n}_{i}"), ((v >> i) & 1) == 1);
                }
            }
        };
        let get = |sim: &helion_sim::Sim, n: &str, w: u32| -> u64 {
            if w == 1 {
                sim.sample(n).unwrap_or(0) & 1
            } else {
                (0..w).fold(0u64, |a, i| a | ((sim.sample(&format!("{n}_{i}")).unwrap_or(0) & 1) << i))
            }
        };
        let tick = |sim: &mut helion_sim::Sim| {
            sim.step_posedge(10);
        };
        // Reset
        set(&mut sim, "rstn", 1, 0);
        for _ in 0..3 { tick(&mut sim); }
        set(&mut sim, "rstn", 1, 1);
        set(&mut sim, "S00_AXI_bready", 1, 1);
        set(&mut sim, "S00_AXI_rready", 1, 1);
        set(&mut sim, "S01_AXI_bready", 1, 1);
        set(&mut sim, "S01_AXI_rready", 1, 1);

        // 1. Decoupled write via S00_AXI (AXI3) to GPIO (0x41200000): AW before W!
        set(&mut sim, "S00_AXI_awvalid", 1, 1);
        set(&mut sim, "S00_AXI_awaddr", 32, 0x4120_0000);
        set(&mut sim, "S00_AXI_awid", 4, 0xA);
        set(&mut sim, "S00_AXI_awlen", 4, 0);
        set(&mut sim, "S00_AXI_wvalid", 1, 0);
        assert_eq!(get(&mut sim, "S00_AXI_awready", 1), 1);
        tick(&mut sim);
        set(&mut sim, "S00_AXI_awvalid", 1, 0);
        set(&mut sim, "S00_AXI_wvalid", 1, 1);
        set(&mut sim, "S00_AXI_wdata", 32, 0x5);
        set(&mut sim, "S00_AXI_wstrb", 4, 0xF);
        set(&mut sim, "S00_AXI_wlast", 1, 1);
        tick(&mut sim);
        set(&mut sim, "S00_AXI_wvalid", 1, 0);
        for _ in 0..6 {
            if get(&mut sim, "S00_AXI_bvalid", 1) == 1 { break; }
            tick(&mut sim);
        }
        assert_eq!(get(&mut sim, "S00_AXI_bvalid", 1), 1);
        assert_eq!(get(&mut sim, "S00_AXI_bresp", 2), 0);
        assert_eq!(get(&mut sim, "S00_AXI_bid", 4), 0xA);
        assert_eq!(get(&mut sim, "leds", 4), 0x5);
        tick(&mut sim);

        // 2. Write & read via S01_AXI (AXI4-Lite) to BRAM (0x42000004), then read via S00_AXI verifying RID & RLAST!
        set(&mut sim, "S01_AXI_awvalid", 1, 1);
        set(&mut sim, "S01_AXI_awaddr", 32, 0x4200_0004);
        set(&mut sim, "S01_AXI_wvalid", 1, 1);
        set(&mut sim, "S01_AXI_wdata", 32, 0xCAFE_BABE);
        set(&mut sim, "S01_AXI_wstrb", 4, 0xF);
        tick(&mut sim);
        set(&mut sim, "S01_AXI_awvalid", 1, 0);
        for _ in 0..4 {
            let wr = get(&mut sim, "S01_AXI_wready", 1);
            tick(&mut sim);
            if wr == 1 { break; }
        }
        set(&mut sim, "S01_AXI_wvalid", 1, 0);
        for _ in 0..6 {
            if get(&mut sim, "S01_AXI_bvalid", 1) == 1 { break; }
            tick(&mut sim);
        }
        assert_eq!(get(&mut sim, "S01_AXI_bvalid", 1), 1);
        tick(&mut sim);

        set(&mut sim, "S00_AXI_arvalid", 1, 1);
        set(&mut sim, "S00_AXI_araddr", 32, 0x4200_0004);
        set(&mut sim, "S00_AXI_arid", 4, 0x5);
        set(&mut sim, "S00_AXI_arlen", 4, 0);
        tick(&mut sim);
        set(&mut sim, "S00_AXI_arvalid", 1, 0);
        for _ in 0..6 {
            if get(&mut sim, "S00_AXI_rvalid", 1) == 1 { break; }
            tick(&mut sim);
        }
        assert_eq!(get(&mut sim, "S00_AXI_rvalid", 1), 1);
        assert_eq!(get(&mut sim, "S00_AXI_rlast", 1), 1);
        assert_eq!(get(&mut sim, "S00_AXI_rid", 4), 0x5);
        assert_eq!(get(&mut sim, "S00_AXI_rdata", 32), 0xCAFE_BABE);
        tick(&mut sim);

        // 3. Unmapped write (DECERR) must wait for WVALID+WLAST before raising BVALID!
        set(&mut sim, "S00_AXI_awvalid", 1, 1);
        set(&mut sim, "S00_AXI_awaddr", 32, 0x5000_0000);
        set(&mut sim, "S00_AXI_awid", 4, 0x3);
        set(&mut sim, "S00_AXI_wvalid", 1, 0);
        set(&mut sim, "S00_AXI_wlast", 1, 0);
        tick(&mut sim);
        set(&mut sim, "S00_AXI_awvalid", 1, 0);
        assert_eq!(get(&mut sim, "S00_AXI_bvalid", 1), 0, "DECERR bvalid must wait for W");
        set(&mut sim, "S00_AXI_wvalid", 1, 1);
        set(&mut sim, "S00_AXI_wlast", 1, 1);
        tick(&mut sim);
        set(&mut sim, "S00_AXI_wvalid", 1, 0);
        set(&mut sim, "S00_AXI_wlast", 1, 0);
        assert_eq!(get(&mut sim, "S00_AXI_bvalid", 1), 1);
        assert_eq!(get(&mut sim, "S00_AXI_bresp", 2), 3);
        assert_eq!(get(&mut sim, "S00_AXI_bid", 4), 0x3);
    }
}
