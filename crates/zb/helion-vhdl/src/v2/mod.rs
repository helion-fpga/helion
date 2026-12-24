//! Helion's VHDL front end: parse, elaborate and symbolically execute the
//! synthesizable subset of VHDL-2008, then hand flat SystemVerilog to
//! `helion_sv`. Anything outside the supported subset is a hard error with
//! a line number; nothing is silently dropped.

pub mod ast;
pub mod dag;
pub mod elab;
pub mod emit;
pub mod exec;
pub mod expr;
pub mod lex;
pub mod parse;

pub use dag::{set_carry_arith, set_native_mul};

/// Translate VHDL source to flat SystemVerilog. `top` picks the top-level
/// entity; by default the last entity that no other entity instantiates.
thread_local! {
    static WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static FILE_DIRS: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Where a `file ... open read_mode is "name"` with a relative name is
/// looked for after the working directory: the folders of the sources, as
/// the SystemVerilog front end does for `$readmem`.
pub fn set_file_dirs(dirs: Vec<std::path::PathBuf>) {
    FILE_DIRS.with(|d| *d.borrow_mut() = dirs);
}

pub(crate) fn read_text_file(file: &str) -> std::io::Result<String> {
    let first = std::fs::read_to_string(file);
    if first.is_ok() || std::path::Path::new(file).is_absolute() {
        return first;
    }
    FILE_DIRS.with(|d| d.borrow().iter().find_map(|dir| std::fs::read_to_string(dir.join(file)).ok())).map_or(first, Ok)
}

/// The warnings ("line N: ...") of the last translation on this thread.
pub fn take_warnings() -> Vec<String> {
    WARNINGS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

pub fn translate(src: &str, top: Option<&str>) -> Result<String, String> {
    Ok(translate_full(src, top)?.0)
}

/// Like [`translate`], also returning (VHDL name, SV name) pairs for
/// top-level names that had to be renamed because they are SV keywords.
pub fn translate_full(
    src: &str,
    top: Option<&str>,
) -> Result<(String, Vec<(String, String)>), String> {
    translate_with(src, top, &[])
}

/// Like [`translate_full`], with values for the top entity's generics (a
/// Verilog instance's parameters, G189) in place of their defaults.
pub fn translate_with(
    src: &str,
    top: Option<&str>,
    generics: &[(String, elab::TopGeneric)],
) -> Result<(String, Vec<(String, String)>), String> {
    // An array is tried as a memory first. When it is used in a way a memory
    // cannot be (read whole, reset, written in part), the elaborator names it
    // and the translation runs again with that array kept as registers.
    let mut deny = std::collections::HashSet::new();
    loop {
        let mut e = elab::Elab::new();
        e.mem_deny = deny.clone();
        e.top_generics = generics.to_vec();
        let r = parse::parse(src).and_then(|units| {
            e.load(units)?;
            let t = e.pick_top(top)?;
            e.elab_top(&t)?;
            e.emit_sv()
        });
        match r {
            Ok(sv) => {
                WARNINGS.with(|w| *w.borrow_mut() = std::mem::take(&mut e.warnings));
                return Ok((sv, e.renames));
            }
            Err(m) => match m.split('\u{1}').nth(1) {
                Some(name) if deny.insert(name.to_string()) => {}
                _ => return Err(m.replace('\u{1}', "`")),
            },
        }
    }
}

/// The entities of a VHDL source as spelled there, each with its generics
/// and its ports in declaration order.
pub fn entities(src: &str) -> Result<Vec<(String, Vec<String>, Vec<String>)>, String> {
    let names = |l: &[ast::IfDecl]| -> Vec<String> { l.iter().flat_map(|g| g.names.iter().map(|n| n.1.clone())).collect() };
    Ok(parse::parse(src)?
        .into_iter()
        .filter_map(|u| match u.unit {
            ast::Unit::Entity(e) => Some((e.orig, names(&e.generics), names(&e.ports))),
            _ => None,
        })
        .collect())
}
