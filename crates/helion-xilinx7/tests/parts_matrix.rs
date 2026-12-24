//! Multi-part 7-series matrix test (`G186`):
//! Covers `xc7z020clg484-1`, `xc7z010clg400-1`, `xc7a35tcsg324-1`,
//! `xc7a100tcsg324-1`, `xc7a200tfbg676-2`, `xc7k70tfbg676-1`, `xc7s25csga324-1`.
//! Parts whose family DB is absent locally print `SKIP` cleanly instead of failing.

use helion_xilinx7::device::{Device, default_db_root};
use helion_xilinx7::parts;
use helion_xilinx7::xdc_flow;

const MATRIX_PARTS: &[(&str, &str)] = &[
    ("xc7z020clg484-1", "zynq7"),
    ("xc7z010clg400-1", "zynq7"),
    ("xc7a35tcsg324-1", "artix7"),
    ("xc7a100tcsg324-1", "artix7"),
    ("xc7a200tfbg676-2", "artix7"),
    ("xc7k70tfbg676-1", "kintex7"),
    ("xc7s25csga324-1", "spartan7"),
];

#[test]
fn multi_part_seven_series_matrix_builds_bitstreams() {
    let root = default_db_root();
    let fams = parts::families(&root);
    let tmp = std::env::temp_dir().join(format!("helion-x7-matrix-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);

    let sv_path = tmp.join("blinky.sv");
    std::fs::write(
        &sv_path,
        "module blinky(input wire clk, output wire led);\n\
           reg [3:0] cnt = 4'd0;\n\
           always @(posedge clk) cnt <= cnt + 4'd1;\n\
           assign led = cnt[3];\n\
         endmodule\n",
    )
    .unwrap();

    let mut built_count = 0usize;
    for &(part_name, family) in MATRIX_PARTS {
        if !fams.iter().any(|f| f == family) {
            eprintln!("SKIP: matrix part {part_name} ({family} absent in {})", root.display());
            continue;
        }
        let p = parts::resolve(&root, part_name)
            .unwrap_or_else(|e| panic!("failed to resolve {part_name}: {e}"));
        let dev = Device::load_part(&p)
            .unwrap_or_else(|e| panic!("failed to load {part_name}: {e}"));

        // Pick one MRCC/SRCC clock pin and one fabric IOB output pin from the real package CSV.
        let mut pins: Vec<_> = dev
            .package_pins()
            .filter(|pin| pin.site.starts_with("IOB_"))
            .collect();
        pins.sort_by(|a, b| a.pin.cmp(&b.pin));
        let clk_pin = pins
            .iter()
            .find(|pin| pin.pin_function.contains("MRCC") || pin.pin_function.contains("SRCC"))
            .or_else(|| pins.first())
            .expect("part must have IOB pins");
        let led_pin = pins
            .iter()
            .find(|pin| pin.pin != clk_pin.pin)
            .expect("part must have >=2 IOB pins");

        let xdc_path = tmp.join(format!("{part_name}.xdc"));
        let bit_path = tmp.join(format!("{part_name}.bit"));
        std::fs::write(
            &xdc_path,
            format!(
                "set_property PACKAGE_PIN {} [get_ports clk]\n\
                 set_property IOSTANDARD LVCMOS33 [get_ports clk]\n\
                 create_clock -period 20.000 -name sys_clk [get_ports clk]\n\
                 set_property PACKAGE_PIN {} [get_ports led]\n\
                 set_property IOSTANDARD LVCMOS33 [get_ports led]\n\
                 set_output_delay -clock [get_clocks sys_clk] -max 2.000 [get_ports led]\n",
                clk_pin.pin, led_pin.pin
            ),
        )
        .unwrap();

        let mut logs = Vec::new();
        let built = xdc_flow::run(
            sv_path.to_str().unwrap(),
            xdc_path.to_str().unwrap(),
            bit_path.to_str().unwrap(),
            Some("blinky"),
            false,
            "v2",
            part_name,
            None,
            &mut |line| logs.push(line.to_string()),
        )
        .unwrap_or_else(|e| panic!("xdc_flow failed on {part_name}: {e}\nlogs:\n{}", logs.join("\n")))
        .expect("bitstream built");

        assert!(bit_path.is_file(), "{part_name}: .bit not written");
        let bit_bytes = std::fs::read(&bit_path).unwrap();
        assert!(bit_bytes.len() > 1024, "{part_name}: empty .bit ({})", bit_bytes.len());
        assert!(built.slack_ns >= 0.0, "{part_name}: negative slack {}", built.slack_ns);
        assert!(
            !logs.iter().any(|l| l.contains("TIMING-18")),
            "{part_name}: expected zero TIMING-18 with output delay constrained: {logs:?}"
        );
        built_count += 1;
    }

    assert!(built_count >= 1, "at least one matrix part must be built");
    let _ = std::fs::remove_dir_all(&tmp);
}
