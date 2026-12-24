//! FIFO generator (`fifo_generator` 13.x, PG057) from its `.xci`: the
//! common-clock block RAM FIFO with the standard read (data one clock after
//! `rd_en`), `full` and `empty` registered, and an optional synchronous
//! reset that also loads `C_DOUT_RST_VAL` into `dout`. Writes while full and
//! reads while empty are ignored. Other options are refused by name.

use super::Ip;
use std::collections::HashMap;

pub fn fifo_generator(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"));
    let int = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");
    if int("C_INTERFACE_TYPE")? != 0 {
        return Err("only the native interface is supported, not AXI (HELION_GAPS G188)".into());
    }
    if int("C_IMPLEMENTATION_TYPE")? != 0 {
        return Err("only the common-clock block RAM FIFO is supported yet, not independent clocks, distributed RAM or the built-in FIFO (HELION_GAPS G188)".into());
    }
    for k in [
        "C_HAS_RST", "C_EN_SAFETY_CKT", "C_PRELOAD_REGS", "C_HAS_VALID", "C_HAS_WR_ACK", "C_HAS_OVERFLOW", "C_HAS_UNDERFLOW", "C_HAS_ALMOST_FULL", "C_HAS_ALMOST_EMPTY",
        "C_HAS_DATA_COUNT", "C_HAS_RD_DATA_COUNT", "C_HAS_WR_DATA_COUNT", "C_USE_EMBEDDED_REG", "C_USE_PIPELINE_REG", "C_USE_ECC", "C_HAS_MASTER_CE", "C_HAS_SLAVE_CE",
        "C_HAS_INT_CLK", "C_HAS_BACKUP", "C_HAS_MEMINIT_FILE",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }
    if int("C_PROG_FULL_TYPE").unwrap_or(0) != 0 || int("C_PROG_EMPTY_TYPE").unwrap_or(0) != 0 {
        return Err("programmable full/empty flags are not supported yet (HELION_GAPS G188)".into());
    }
    let (w, depth) = (int("C_DIN_WIDTH")?, int("C_WR_DEPTH")?);
    if int("C_DOUT_WIDTH")? != w || int("C_RD_DEPTH")? != depth {
        return Err("read and write sides of different widths are not supported yet (HELION_GAPS G188)".into());
    }
    if w == 0 || depth < 2 || !depth.is_power_of_two() {
        return Err(format!("a FIFO {w} bits wide and {depth} deep is not one the generator makes"));
    }
    let a = depth.trailing_zeros();
    let srst = on("C_HAS_SRST");
    let rst_val = format!("{w}'h{}", get("C_DOUT_RST_VAL").unwrap_or("0"));
    let full_rst = if on("C_FULL_FLAGS_RST_VAL") { "1'b1" } else { "1'b0" };
    let (r, mut inputs) = if srst { ("srst", vec!["clk", "srst"]) } else { ("1'b0", vec!["clk"]) };
    inputs.extend(["din", "wr_en", "rd_en"]);
    let ports = format!("input clk, {}input [{}:0] din, input wr_en, input rd_en, output [{}:0] dout, output full, output empty", if srst { "input srst, " } else { "" }, w - 1, w - 1);
    // The read register in the form block RAM inference takes: loads on a
    // read, and on the reset when the reset clears `dout` too (RSTRAM).
    let read = match srst && on("C_USE_DOUT_RST") {
        true => format!("always @(posedge clk) if (re | srst) begin if (srst) q <= {rst_val}; else q <= mem[rp]; end"),
        false => "always @(posedge clk) if (re) q <= mem[rp];".to_string(),
    };
    let sv = format!(
        "module {name} ({ports});
  reg [{w1}:0] mem [0:{d1}];
  reg [{a1}:0] wp = 0, rp = 0;
  reg [{a}:0] n = 0;
  reg e = 1'b1, f = 1'b0;
  reg [{w1}:0] q = {rst_val};
  wire we = wr_en & ~f & ~{r};
  wire re = rd_en & ~e & ~{r};
  wire [{a}:0] n1 = n + we - re;
  always @(posedge clk) if (we) mem[wp] <= din;
  {read}
  always @(posedge clk) if ({r}) begin wp <= 0; rp <= 0; n <= 0; e <= 1'b1; f <= {full_rst}; end
    else begin if (we) wp <= wp + 1'b1; if (re) rp <= rp + 1'b1; n <= n1; e <= n1 == 0; f <= n1 == {depth}; end
  assign dout = q;
  assign full = f;
  assign empty = e;
endmodule
",
        w1 = w - 1,
        d1 = depth - 1,
        a1 = a - 1,
    );
    Ok(Ip { module: name.to_string(), sv, inputs: inputs.into_iter().map(String::from).collect(), outputs: vec!["dout".into(), "full".into(), "empty".into()], note: String::new() })
}
