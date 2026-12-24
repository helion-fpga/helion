//! DSP48E2 fail-loud regression tests.
//!
//! No DSP48E2 config-bit encoding exists in any public source (search
//! record: `crates/helion-ultrascale/data/DSP48E2_SEARCH.md`), but
//! e4bc6cd4 lifted the blanket block for the attributes whose bits
//! were measured by black-box fuzzing (see `src/dsp_fuzz.rs` and
//! `data/vivado_fuzz_xcku3p.tsv`): an attribute at its base value
//! (for example AREG=1, registers default to 1) is accepted and emits
//! nothing, and a measured non-base value (for example AMULTSEL=AD)
//! emits exactly its measured bits. Anything else on a DSP tile still
//! refuses with the specific `BitgenError::Dsp48e2Blocked` variant,
//! never with a generic `UnknownFeature` / `UnknownTileType`, and never
//! emits a bitstream. The guard tests below therefore use the
//! unmeasured AREG.0 spelling, so they still prove the refusal.
//!
//! The FASM spellings below are test inputs to the detector only. They
//! are not claimed to be real FASM vocabulary: no DSP vocabulary exists
//! until Vivado fuzzing job 2 lands the encoding.

use helion_ultrascale::BitRef;
use helion_ultrascale::bitgen::{
    BitgenError, StubDevice, StubSegbitsDb, emit_bitstream, emit_frames,
};

fn test_device() -> StubDevice {
    StubDevice::new(
        "xcku3p",
        Some(0x04A6_3093),
        vec![
            ("SLICE_X0Y0".to_string(), "CLEL_L".to_string(), 0x500),
            // The DSP tile resolves in this stub on purpose: the guard
            // must fire even when the device knows the tile.
            ("DSP48E2_X0Y0".to_string(), "DSP".to_string(), 0x700),
            ("DSP_X0Y0".to_string(), "DSP".to_string(), 0x700),
        ],
        vec![0x500, 0x700],
    )
}

fn test_db() -> StubSegbitsDb {
    let mut lut: Vec<BitRef> = Vec::new();
    for bit in (0..64).rev() {
        lut.push(BitRef::set(12, bit));
    }
    StubSegbitsDb::new(vec![
        (
            "CLEL_L".to_string(),
            "A6LUT.INIT[63:0]".to_string(),
            lut,
        ),
        // A hypothetical DSP segbits entry, planted to prove the guard
        // fires before lookup: even if a DB entry existed, the emitter
        // must not trust it, because no public source provides it.
        (
            "DSP".to_string(),
            "AREG".to_string(),
            vec![BitRef::set(0, 0)],
        ),
    ])
}

fn blocked(tile: &str, feature: &str, err: &BitgenError) {
    assert_eq!(
        err,
        &BitgenError::Dsp48e2Blocked {
            tile: tile.to_string(),
            feature: feature.to_string(),
        },
        "expected Dsp48e2Blocked, got {err}"
    );
    let msg = err.to_string();
    assert!(msg.contains("DSP48E2"), "message names DSP48E2: {msg}");
    assert!(msg.contains("fuzzing job 2"), "message names job 2: {msg}");
    assert!(
        msg.contains("refusing to emit guessed bits"),
        "message states the refusal: {msg}"
    );
}

#[test]
fn dsp_site_tile_errors_with_dsp_blocked() {
    // AREG=1 is the base value since e4bc6cd4, so it is accepted and
    // emits nothing; the guard uses AREG.0, which has no measured
    // encoding and must still refuse.
    let device = test_device();
    let db = test_db();
    let err = emit_frames("DSP48E2_X0Y0.AREG.0\n", &device, &db).unwrap_err();
    blocked("DSP48E2_X0Y0", "AREG.0", &err);
}

#[test]
fn dsp_site_tile_errors_even_with_db_entry() {
    // The stub DB above carries DSP/AREG. The guard must still fire:
    // a segbits entry with no public source behind it is not an
    // encoding. AREG.0 (not AREG=1, the base value) is the
    // unmeasured spelling, so the refusal is about the attribute,
    // not about the DB lookup.
    let device = test_device();
    let db = test_db();
    let err = emit_frames("DSP48E2_X0Y0.AREG.0\n", &device, &db).unwrap_err();
    blocked("DSP48E2_X0Y0", "AREG.0", &err);
}

#[test]
fn dsp_tile_pip_errors_with_dsp_blocked() {
    let device = test_device();
    let db = test_db();
    let err = emit_frames(
        "DSP_X0Y0.PIP.DSP_DSP48_0_A0.DSP_DSP48_0_A0_PIN\n",
        &device,
        &db,
    )
    .unwrap_err();
    blocked(
        "DSP_X0Y0",
        "PIP.DSP_DSP48_0_A0.DSP_DSP48_0_A0_PIN",
        &err,
    );
}

#[test]
fn dsp_feature_on_dsp_tile_errors_with_dsp_blocked() {
    let device = test_device();
    let db = test_db();
    let err = emit_frames("DSP_X0Y0.DSP48E2.AREG = 1\n", &device, &db).unwrap_err();
    blocked("DSP_X0Y0", "DSP48E2.AREG", &err);
}

#[test]
fn bare_dsp_attribute_errors_with_dsp_blocked() {
    let device = test_device();
    let db = test_db();
    let err = emit_frames("SLICE_X0Y0.USE_MULT = 1\n", &device, &db).unwrap_err();
    blocked("SLICE_X0Y0", "USE_MULT", &err);
}

#[test]
fn dsp_line_among_good_lines_still_blocks_and_emits_nothing() {
    // The DSP line uses the unmeasured AREG.0 spelling: AREG=1 is the
    // base value since e4bc6cd4 and would be accepted, so it cannot
    // prove the block. The good LUT line must not rescue the design:
    // the unmeasured DSP line refuses the whole emission.
    let device = test_device();
    let db = test_db();
    let fasm = "SLICE_X0Y0.A6LUT.INIT[63:0] = 64'h8000000000000001\nDSP48E2_X0Y0.AREG.0\n";
    let err = emit_frames(fasm, &device, &db).unwrap_err();
    blocked("DSP48E2_X0Y0", "AREG.0", &err);
    // End to end: emit_bitstream returns the same error, so no bytes
    // are produced for a design that uses a DSP.
    let err = emit_bitstream(fasm, &device, &db).unwrap_err();
    blocked("DSP48E2_X0Y0", "AREG.0", &err);
}

#[test]
fn dsp_base_value_attribute_among_good_lines_emits_only_the_good_frame() {
    // The other side of the e4bc6cd4 lift: a base-value DSP attribute
    // (AREG=1, registers default to 1) is accepted and emits nothing,
    // so a design with a good LUT line and a base-value DSP line emits
    // exactly the good frame, and the bitstream builds.
    let device = test_device();
    let db = test_db();
    let fasm = "SLICE_X0Y0.A6LUT.INIT[63:0] = 64'h8000000000000001\nDSP48E2_X0Y0.AREG = 1\n";
    let frames = emit_frames(fasm, &device, &db).unwrap();
    assert_eq!(frames.len(), 1, "base-value DSP line must add no frame");
    let frame = frames.get(&0x50C).unwrap();
    assert_eq!(frame[0], 0x0000_0001);
    assert_eq!(frame[1], 0x8000_0000);
    // No emit_bitstream assertion here: the stub device's config order
    // (0x500, 0x700) does not cover the LUT frame 0x50C, so bitstream
    // assembly would fail with FrameNotInConfigOrder for reasons
    // unrelated to the DSP line. The frames assertion above is the
    // point: the base-value DSP line adds no frame.
}

#[test]
fn non_dsp_unknown_feature_is_still_unknown_feature() {
    // The detector must not swallow ordinary unknown features: those
    // stay UnknownFeature, so a typo keeps its old diagnosis.
    let device = test_device();
    let db = test_db();
    let err = emit_frames("SLICE_X0Y0.BOGUS_FEATURE\n", &device, &db).unwrap_err();
    assert_eq!(
        err,
        BitgenError::UnknownFeature {
            tile: "SLICE_X0Y0".to_string(),
            feature: "BOGUS_FEATURE".to_string(),
        }
    );
}

#[test]
fn good_lut_design_still_emits() {
    // The guard must not change behavior for non-DSP designs.
    let device = test_device();
    let db = test_db();
    let frames = emit_frames(
        "SLICE_X0Y0.A6LUT.INIT[63:0] = 64'h8000000000000001\n",
        &device,
        &db,
    )
    .unwrap();
    assert_eq!(frames.len(), 1);
    let frame = frames.get(&0x50C).unwrap();
    assert_eq!(frame[0], 0x0000_0001);
    assert_eq!(frame[1], 0x8000_0000);
}
