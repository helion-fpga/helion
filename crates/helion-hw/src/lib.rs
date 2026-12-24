//! IEEE 1149.1 TAP + helion-prog + cable detect (sim + openFPGALoader USB).
//!
//! openFPGALoader-class usefulness for HAD: list/detect programming targets,
//! load a `.hbits` from the last implement, program over the sim cable
//! (TAP CFG_W) **or** spawn `openFPGALoader` when on PATH with a USB probe,
//! and report clear errors when nothing is attached / OFL missing.
//!
//! Optional **`usb-native`** feature enables [`rusb`] FTDI (VID 0x0403) enumeration
//! via [`native_usb`] and a real **MPSSE opcode path** via [`native_mpsse`]
//! ([`NativeFtdiMpsse`]: open device when present, encode IR/DR for CFG_W/STAT,
//! INOUT STAT TDO capture + [`parse_stat_tdo_mpsse`]; persistent FTDI session; mock roundtrip tested).
//! Without a device, native returns honest `Io` (never invents STAT). Without the
//! feature, [`NativeFtdiMpsse`] / stub return `NotImplemented` → OFL fallback.
//! [`mpsse_sim`] remains the in-process bitbang CFG_W+STAT harness (sim fabric DONE
//! only — **not** board DONE). [`refuse_empty_bitstream`] gates **OFL / native /
//! lab / overlay** honesty paths — it is not a global ban across Sim/`MpsseSim`
//! fabric programming (sim may still report fabric DONE on empty by design).
//! HAD board IDs / `HELION_OFL_BOARD` live in [`HAD_KNOWN_BOARDS`]. OFL verify
//! parse stays honest (`TAP_readback=none`).
//! No UNISIM/AMD IP — HAD is Helion's story.

use helion_bits::Bitstream;

/// Stable refuse codes — identical literals to [`helion_bits`] (CI/lab-assertable).
pub use helion_bits::{ERR_CODE_EMPTY_BITSTREAM, ERR_CODE_USB_0};
use helion_device::Device;
use helion_fabric::{Fabric, Stat};
use std::cell::Cell;

pub mod jtag_cable;
pub mod jtag_engine;
pub mod mock_ftdi;
pub mod mpsse;
pub mod mpsse_sim;
pub mod native_cfgmem;
pub mod native_mpsse;
mod tap_ports;
use tap_ports::user_index;
pub mod usb_ftdi;
pub use jtag_cable::{CableKind, JtagCable, usr1_upload_rle_via};
pub use jtag_engine::{ChainDevice, JtagEngine, JtagState, MpssePort, known_ir_len};
pub use mock_ftdi::{GenericTap, MockChainDevice, MockFtdi, X7Tap};
pub use native_cfgmem::SpiOverJtag;
pub use tap_ports::{is_user_chain, user_chain_ir};
pub use usb_ftdi::{UsbFtdiPort, open_usb_ftdi, strip_modem_status};
pub mod native_usb;
pub use mpsse_sim::{FtdiBitbangSim, MpsseSimError};
pub use native_mpsse::{
    MPSSE_CLK_TMS_OUT_NEG_LSB, MPSSE_SET_CLK_DIVISOR, MpsseOpcodeBuilder, NativeFtdiMpsse,
    X7ProgramReport, native_mpsse_status_note, program_x7_mpsse_sim, try_native_mpsse_program,
    try_native_mpsse_program_stat, try_native_mpsse_program_x7, x7_bit_payload_with_shutdown,
    x7_bit_swap_bytes, x7_encode_program_mpsse_stream, x7_program_engine,
};
pub use native_usb::{
    FTDI_VID, FtdiDeviceInfo, NativeUsbScan, enumerate_ftdi,
    feature_enabled as usb_native_feature_enabled,
};
pub mod bitstream_crypto;
pub mod cfgmem;
pub mod cfgmem_device;
pub mod spi_flash;
pub mod xvc;
pub use bitstream_crypto::{
    AUTH_BITSTREAM_MAGIC, CryptoStatBits, DeviceKeyStore, KeySource, aes256_encrypt_block,
    derive_rolled_key, encrypt_and_sign_bitstream, hmac_sha256, program_authenticated_bitstream,
    sha256_digest, verify_and_decrypt_bitstream,
};
pub use cfgmem::{
    CFG_BUS_WIDTH_DETECT, CFG_BUS_WIDTH_SYNC, CFG_CMD_IPROG, CFG_DUMMY_WORD, CFG_SYNC_WORD,
    CfgBusWidth, MULTIBOOT_HEADER_MAGIC, MultiBootConfig, MultiBootHeader, MultiBootLoadReport,
    build_multiboot_flash_image, crc32_ieee, decode_multiboot_header, encode_multiboot_header,
    parse_cfgmem_mcs, parse_cfgmem_mcs_at, simulate_multiboot_load, swap_bits_in_byte, swap_byte_bits,
    write_cfgmem_bin, write_cfgmem_mcs,
};
pub use cfgmem_device::{
    CFGMEM_PARTS, CfgMemFormat, CfgMemImage, CfgMemInterface, CfgMemPart, CfgMemProgramOpts,
    CfgMemReport, CfgMemSession, find_cfgmem_part, read_cfgmem_file, write_cfgmem,
};
pub use spi_flash::{
    DEFAULT_JEDEC_ID, FlashVerifyReport, JtagSpiBridge, SPI_CMD_BE, SPI_CMD_PP, SPI_CMD_QREAD,
    SPI_CMD_RDID, SPI_CMD_RDSR, SPI_CMD_READ, SPI_CMD_SE, SPI_CMD_WRDI, SPI_CMD_WREN,
    SPI_PAGE_SIZE, SPI_SECTOR_SIZE, SPI_STATUS_WEL, SPI_STATUS_WIP, SpiFlashSim,
};
pub use xvc::{
    XVC_DEFAULT_MAX_VECTOR_LEN, XVC_DEFAULT_TCK_NS, XVC_VERSION, XvcClient, XvcServer,
    XvcServerInfo, XvcTcpServerHandle, XvcTransport, spawn_xvc_tcp_server,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TapState {
    TestLogicReset,
    RunTestIdle,
    SelectDr,
    CaptureDr,
    ShiftDr,
    Exit1Dr,
    PauseDr,
    Exit2Dr,
    UpdateDr,
    SelectIr,
    CaptureIr,
    ShiftIr,
    Exit1Ir,
    PauseIr,
    Exit2Ir,
    UpdateIr,
}

pub const IR_IDCODE: u8 = 0b000011;
pub const IR_STAT: u8 = 0b010010;
pub const IR_CFG_W: u8 = 0b010000;
/// USER1-class IR: ILA capture-RAM / fabric BRAM sample-buffer DR (64-bit).
///
/// Capture-DR loads `bram_read_word(usr1_major, usr1_addr)` in raw mode, or the next
/// RLE token when bit62 arm is active; Shift-DR scans 64 bits LSB-first; Update-DR
/// either sets the BRAM pointer (TDI bit63=1; bit62=1 arms RLE encode of N words),
/// advances the RLE token cursor, or auto-increments the address (TDI bit63=0).
/// This is the JTAG upload path for deep ILA — not a host `bram_read_word` backdoor.
pub const IR_USR1: u8 = 0b000010;
/// BSCAN user chains 2..4. Each ends in a 64-bit user data register: Update-DR
/// latches the shifted word, Capture-DR loads the latched word back.
pub const IR_USR2: u8 = 0b100010;
pub const IR_USR3: u8 = 0b100011;
pub const IR_USR4: u8 = 0b100100;
/// Configuration-flash SPI access (the Lattice `LSC_PROG_SPI` style): while
/// this IR is active and the board wires a flash to the config SPI pins,
/// Shift-DR drives MOSI from TDI and TDO returns MISO; CS# is low from
/// Capture-DR to Update-DR. See [`Tap::attach_config_flash`].
pub const IR_SPI_ACCESS: u8 = 0b111010;
/// IEEE 1149.1 BYPASS (all ones): 1-bit DR that captures 0.
pub const IR_BYPASS: u8 = 0b111111;

/// Magic in bits[63:48] of the first Capture-DR word after an RLE arm.
pub const USR1_RLE_HEADER_MAGIC: u16 = 0xC0DE;

/// Escape run-length: next DR word is the full 64-bit sample value.
pub const USR1_RLE_ESCAPE_RUN: u16 = 0xFFFF;

#[derive(Clone, Debug)]
pub struct Tap {
    pub state: TapState,
    pub ir: u8,
    fabric: Fabric,
    ir_shift: u8,
    /// DR shift register (IDCODE/STAT: low 32 bits; USR1: full 64-bit BRAM word).
    dr_shift: u64,
    shlen: u8,
    /// CFG_W payload accumulating during Shift-DR (`IR_CFG_W`), LSB-first per byte.
    cfg_buf: Vec<u8>,
    /// Bit count written into [`Self::cfg_buf`] for the current CFG_W DR scan.
    cfg_bit_count: u32,
    /// Last CFG_W Update-DR decode/program error (cleared on successful commit).
    cfg_last_err: Option<String>,
    /// USR1 capture-RAM pointer: BRAM major (packed `ila_capture_ram`).
    usr1_major: u16,
    /// USR1 word address within that BRAM.
    usr1_addr: u32,
    /// Optional ring wrap for auto-increment (`0` = no wrap).
    usr1_wrap: u32,
    /// When set, Capture-DR emits RLE tokens (header + runs) instead of raw BRAM words.
    usr1_rle_active: bool,
    /// Encoded RLE stream queued at arm time (header at [0]).
    usr1_rle_queue: Vec<u64>,
    /// Next token index for Capture-DR while `usr1_rle_active`.
    usr1_rle_idx: usize,
    /// USER2..USER4 64-bit user data registers.
    user_regs: [u64; 3],
    /// Board-wired configuration flash reached by [`IR_SPI_ACCESS`].
    spi: Option<tap_ports::ConfigFlashPort>,
}

impl Tap {
    pub fn new(dev: &Device) -> Self {
        Self {
            state: TapState::TestLogicReset,
            ir: IR_IDCODE,
            fabric: Fabric::new(dev),
            ir_shift: 0,
            dr_shift: 0,
            shlen: 0,
            cfg_buf: Vec::new(),
            cfg_bit_count: 0,
            cfg_last_err: None,
            usr1_major: 0,
            usr1_addr: 0,
            usr1_wrap: 0,
            usr1_rle_active: false,
            usr1_rle_queue: Vec::new(),
            usr1_rle_idx: 0,
            user_regs: [0; 3],
            spi: None,
        }
    }

    /// IEEE 1149.1 IR length for Helion TAP (matches `IR_*` 6-bit opcodes).
    pub const IR_LEN: u8 = 6;

    /// In-process fabric (sim / bitbang harness). Not a board probe.
    pub fn fabric(&self) -> &Fabric {
        &self.fabric
    }

    /// Mutable fabric for deep ILA arm (step + BRAM fill) on the same die the TAP scans.
    pub fn fabric_mut(&mut self) -> &mut Fabric {
        &mut self.fabric
    }

    /// Last CFG_W Update-DR error, if any.
    pub fn cfg_last_err(&self) -> Option<&str> {
        self.cfg_last_err.as_deref()
    }

    /// One simulated TCK: sample TDO, shift TDI if in Shift-*, then apply TMS.
    ///
    /// Bit-accurate path used by [`mpsse_sim`] — independent of the high-level
    /// [`Self::shift_ir`] shortcut used by the sim cable program path.
    ///
    /// When `IR_CFG_W` is active, Shift-DR appends TDI bits into [`Self::cfg_buf`]
    /// and Update-DR commits via [`Bitstream::from_packets`] + fabric program/startup
    /// (sim fabric DONE only).
    pub fn tick(&mut self, tms: bool, tdi: bool) -> bool {
        let tdo = match self.state {
            TapState::ShiftIr | TapState::CaptureIr => (self.ir_shift & 1) != 0,
            TapState::ShiftDr if self.ir == IR_SPI_ACCESS => self.spi_miso(),
            TapState::ShiftDr | TapState::CaptureDr => (self.dr_shift & 1) != 0,
            _ => false,
        };

        match self.state {
            TapState::ShiftIr => {
                // 6-bit IR, LSB-first: shift right, insert TDI at bit 5.
                self.ir_shift =
                    ((self.ir_shift >> 1) & 0x1f) | (u8::from(tdi) << (Self::IR_LEN - 1));
                self.shlen = self.shlen.saturating_add(1);
            }
            TapState::ShiftDr => {
                if self.ir == IR_SPI_ACCESS {
                    self.spi_mosi(tdi);
                } else if self.ir == IR_BYPASS {
                    self.dr_shift = u64::from(tdi);
                } else if is_user_chain(self.ir) {
                    self.dr_shift = (self.dr_shift >> 1) | ((u64::from(tdi)) << 63);
                    self.shlen = self.shlen.saturating_add(1);
                } else if self.ir == IR_CFG_W {
                    // Variable-length CFG_W stream (full `.hbits` packets).
                    let byte_i = (self.cfg_bit_count / 8) as usize;
                    let bit_i = (self.cfg_bit_count % 8) as u8;
                    if self.cfg_buf.len() <= byte_i {
                        self.cfg_buf.resize(byte_i + 1, 0);
                    }
                    if tdi {
                        self.cfg_buf[byte_i] |= 1 << bit_i;
                    }
                    self.cfg_bit_count = self.cfg_bit_count.saturating_add(1);
                } else if self.ir == IR_USR1 {
                    // 64-bit USR1 DR: ILA capture-RAM word (LSB first).
                    self.dr_shift = (self.dr_shift >> 1) | ((u64::from(tdi)) << 63);
                    self.shlen = self.shlen.saturating_add(1);
                } else {
                    // 32-bit DR window for IDCODE/STAT.
                    self.dr_shift = (self.dr_shift >> 1) | ((u64::from(tdi)) << 31);
                    self.shlen = self.shlen.saturating_add(1);
                }
            }
            _ => {}
        }

        let prev = self.state;
        self.tms(tms);

        if self.state == TapState::TestLogicReset && prev != TapState::TestLogicReset {
            // IEEE 1149.1: Test-Logic-Reset selects IDCODE.
            self.ir = IR_IDCODE;
            self.spi_release();
        }
        if self.state == TapState::CaptureIr && prev != TapState::CaptureIr {
            self.ir_shift = self.ir & 0x3f;
            self.shlen = 0;
        }
        if self.state == TapState::CaptureDr && prev != TapState::CaptureDr {
            self.dr_shift = match self.ir {
                IR_IDCODE => u64::from(self.fabric.idcode),
                IR_STAT => u64::from(self.fabric.stat.word()),
                IR_USR1 => self.usr1_capture_dr_word(),
                IR_USR2 | IR_USR3 | IR_USR4 => self.user_regs[user_index(self.ir)],
                IR_SPI_ACCESS => {
                    self.spi_select();
                    0
                }
                IR_CFG_W => {
                    self.cfg_buf.clear();
                    self.cfg_bit_count = 0;
                    self.cfg_last_err = None;
                    0
                }
                _ => 0,
            };
            self.shlen = 0;
        }
        if self.state == TapState::UpdateIr && prev != TapState::UpdateIr {
            self.ir = self.ir_shift & 0x3f;
        }
        if self.state == TapState::UpdateDr && prev != TapState::UpdateDr {
            if self.ir == IR_CFG_W && !self.cfg_buf.is_empty() {
                let stream = tap_ports::cfg_sync(&self.cfg_buf, self.cfg_bit_count as usize);
                match Bitstream::from_packets(&stream) {
                    Ok(bits) => match self.fabric.program(&bits) {
                        Ok(()) => {
                            self.fabric.finish_startup();
                            self.cfg_last_err = None;
                        }
                        Err(e) => {
                            self.cfg_last_err = Some(e);
                        }
                    },
                    Err(e) => {
                        self.cfg_last_err = Some(e);
                    }
                }
            } else if self.ir == IR_USR1 {
                self.usr1_update_dr();
            } else if is_user_chain(self.ir) {
                self.user_regs[user_index(self.ir)] = self.dr_shift;
            } else if self.ir == IR_SPI_ACCESS {
                self.spi_release();
            }
        }
        tdo
    }

    /// 5× TMS=1 → Test-Logic-Reset.
    pub fn reset(&mut self) {
        self.state = TapState::TestLogicReset;
        self.ir = IR_IDCODE;
    }

    fn tms(&mut self, tms: bool) {
        use TapState::*;
        self.state = match (self.state, tms) {
            (TestLogicReset, false) => RunTestIdle,
            (TestLogicReset, true) => TestLogicReset,
            (RunTestIdle, true) => SelectDr,
            (RunTestIdle, false) => RunTestIdle,
            (SelectDr, true) => SelectIr,
            (SelectDr, false) => CaptureDr,
            (CaptureDr, false) => ShiftDr,
            (CaptureDr, true) => Exit1Dr,
            (ShiftDr, false) => ShiftDr,
            (ShiftDr, true) => Exit1Dr,
            (Exit1Dr, true) => UpdateDr,
            (Exit1Dr, false) => PauseDr,
            (PauseDr, false) => PauseDr,
            (PauseDr, true) => Exit2Dr,
            (Exit2Dr, false) => ShiftDr,
            (Exit2Dr, true) => UpdateDr,
            (UpdateDr, false) => RunTestIdle,
            (UpdateDr, true) => SelectDr,
            (SelectIr, true) => TestLogicReset,
            (SelectIr, false) => CaptureIr,
            (CaptureIr, false) => ShiftIr,
            (CaptureIr, true) => Exit1Ir,
            (ShiftIr, false) => ShiftIr,
            (ShiftIr, true) => Exit1Ir,
            (Exit1Ir, true) => UpdateIr,
            (Exit1Ir, false) => PauseIr,
            (PauseIr, false) => PauseIr,
            (PauseIr, true) => Exit2Ir,
            (Exit2Ir, false) => ShiftIr,
            (Exit2Ir, true) => UpdateIr,
            (UpdateIr, false) => RunTestIdle,
            (UpdateIr, true) => SelectDr,
        };
    }

    pub fn shift_ir(&mut self, val: u8) {
        self.reset();
        self.tms(false); // idle
        self.tms(true); // select-dr
        self.tms(true); // select-ir
        self.tms(false); // capture-ir
        self.tms(false); // shift-ir
        self.ir_shift = val;
        self.ir = val;
        self.tms(true); // exit1-ir
        self.tms(true); // update-ir
        self.tms(false); // idle
        let _ = self.shlen;
    }

    pub fn read_idcode(&mut self) -> u32 {
        self.shift_ir(IR_IDCODE);
        self.fabric.idcode
    }

    pub fn read_stat(&mut self) -> Stat {
        self.shift_ir(IR_STAT);
        self.fabric.stat.clone()
    }

    /// CFG_W: TAP IR then load frames into the fabric (sim cable).
    pub fn program(&mut self, bits: &Bitstream) -> Result<Stat, String> {
        self.shift_ir(IR_CFG_W);
        self.fabric.program(bits)?;
        self.fabric.finish_startup();
        Ok(self.read_stat())
    }

    /// Capture-DR payload for `IR_USR1`: raw BRAM word, or next RLE token.
    fn usr1_capture_dr_word(&mut self) -> u64 {
        if self.usr1_rle_active {
            if self.usr1_rle_idx < self.usr1_rle_queue.len() {
                self.usr1_rle_queue[self.usr1_rle_idx]
            } else {
                0
            }
        } else {
            self.fabric
                .bram_read_word(self.usr1_major, self.usr1_addr as usize)
        }
    }

    /// USR1 Update-DR: pointer/RLE-arm (bit63=1) or advance (bit63=0).
    ///
    /// Command word (TDI after 64-bit Shift-DR):
    /// - bit63=1, bit62=0 → raw ptr: `major`=[47:32], `wrap`=[31:16], `addr`=[15:0]
    /// - bit63=1, bit62=1 → RLE arm: also `n_samples`=[61:48]; encode ring into token queue
    /// - bit63=0 → if RLE active, advance token cursor; else `usr1_addr += 1` (mod wrap)
    fn usr1_update_dr(&mut self) {
        let v = self.dr_shift;
        if (v >> 63) & 1 == 1 {
            self.usr1_major = ((v >> 32) & 0xffff) as u16;
            self.usr1_wrap = ((v >> 16) & 0xffff) as u32;
            self.usr1_addr = (v & 0xffff) as u32;
            if (v >> 62) & 1 == 1 {
                let n = ((v >> 48) & 0x3fff) as usize;
                self.usr1_arm_rle(n);
            } else {
                self.usr1_rle_active = false;
                self.usr1_rle_queue.clear();
                self.usr1_rle_idx = 0;
            }
        } else if self.usr1_rle_active {
            self.usr1_rle_idx = self.usr1_rle_idx.saturating_add(1);
            if self.usr1_rle_idx >= self.usr1_rle_queue.len() {
                self.usr1_rle_active = false;
            }
        } else if self.usr1_wrap > 0 {
            self.usr1_addr = (self.usr1_addr + 1) % self.usr1_wrap;
        } else {
            self.usr1_addr = self.usr1_addr.wrapping_add(1);
        }
    }

    /// Read `n` ring words from capture BRAM and build the RLE token queue (header + runs).
    fn usr1_arm_rle(&mut self, n: usize) {
        let wrap = if self.usr1_wrap == 0 {
            n.max(1) as u32
        } else {
            self.usr1_wrap
        };
        let mut raw = Vec::with_capacity(n);
        let mut addr = self.usr1_addr;
        for _ in 0..n {
            raw.push(self.fabric.bram_read_word(self.usr1_major, addr as usize));
            addr = (addr + 1) % wrap;
        }
        let tokens = rle_encode_words(&raw);
        let header = ((USR1_RLE_HEADER_MAGIC as u64) << 48)
            | ((n as u64) << 32)
            | ((tokens.len() as u64) << 16)
            | ((1 + tokens.len()) as u64);
        self.usr1_rle_queue.clear();
        self.usr1_rle_queue.push(header);
        self.usr1_rle_queue.extend(tokens);
        self.usr1_rle_idx = 0;
        self.usr1_rle_active = true;
    }

    /// Build USR1 pointer-command TDI word (raw mode).
    pub fn usr1_ptr_cmd(major: u16, addr: u32, wrap: u32) -> u64 {
        (1u64 << 63)
            | ((u64::from(major) & 0xffff) << 32)
            | ((u64::from(wrap) & 0xffff) << 16)
            | (u64::from(addr) & 0xffff)
    }

    /// Build USR1 RLE-arm command: bit63|bit62 + n_samples[61:48] + major/wrap/addr.
    pub fn usr1_rle_cmd(major: u16, addr: u32, wrap: u32, n_samples: usize) -> u64 {
        let n = (n_samples as u64) & 0x3fff;
        (1u64 << 63)
            | (1u64 << 62)
            | (n << 48)
            | ((u64::from(major) & 0xffff) << 32)
            | ((u64::from(wrap) & 0xffff) << 16)
            | (u64::from(addr) & 0xffff)
    }

    /// High-level 64-bit DR shift while `IR_USR1` (or any non-CFG_W IR using 64-bit window).
    /// Applies Capture → Shift → Update semantics without requiring bitbang ticks.
    pub fn shift_dr_u64(&mut self, tdi_val: u64) -> u64 {
        // Capture-DR
        self.dr_shift = match self.ir {
            IR_IDCODE => u64::from(self.fabric.idcode),
            IR_STAT => u64::from(self.fabric.stat.word()),
            IR_USR1 => self.usr1_capture_dr_word(),
            _ => 0,
        };
        let captured = self.dr_shift;
        // Shift-DR 64, LSB first — TDO sequence reconstructs `captured`.
        let mut dr = self.dr_shift;
        for i in 0..64 {
            let tdi = ((tdi_val >> i) & 1) != 0;
            dr = (dr >> 1) | ((u64::from(tdi)) << 63);
        }
        self.dr_shift = dr;
        // Update-DR
        if self.ir == IR_USR1 {
            self.usr1_update_dr();
        }
        let _ = captured;
        // With LSB-first scan, scanned-out word equals Capture-DR value.
        captured
    }

    /// Select `IR_USR1` and set capture-RAM pointer (+ optional ring wrap).
    pub fn usr1_set_ptr(&mut self, major: u16, addr: u32, wrap: u32) {
        self.shift_ir(IR_USR1);
        let _ = self.shift_dr_u64(Self::usr1_ptr_cmd(major, addr, wrap));
    }

    /// One USR1 data DR: Capture BRAM word at pointer, scan it out, auto-increment.
    pub fn usr1_read_inc(&mut self) -> u64 {
        if self.ir != IR_USR1 {
            self.shift_ir(IR_USR1);
        }
        self.shift_dr_u64(0)
    }

    /// Upload `n` words from fabric BRAM major via USR1 JTAG DR scans (ring wrap).
    pub fn usr1_upload_bram(&mut self, major: u16, start: u32, n: usize, wrap: u32) -> Vec<u64> {
        let wrap = if wrap == 0 { n as u32 } else { wrap };
        self.usr1_set_ptr(major, start % wrap, wrap);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.usr1_read_inc());
        }
        out
    }

    /// Compressed upload: TAP RLE-encodes the ring; host scans header + tokens and expands.
    ///
    /// `dr_scans` counts 64-bit data DR shifts after the arm command (header + tokens).
    /// Honest compression: `dr_scans` is `1 + n_tokens` and is `< n` when runs collapse.
    pub fn usr1_upload_bram_rle(
        &mut self,
        major: u16,
        start: u32,
        n: usize,
        wrap: u32,
    ) -> Usr1RleUpload {
        let wrap = if wrap == 0 { n as u32 } else { wrap };
        let start = if wrap == 0 { start } else { start % wrap };
        self.shift_ir(IR_USR1);
        let _ = self.shift_dr_u64(Self::usr1_rle_cmd(major, start, wrap, n));
        let header = self.shift_dr_u64(0);
        let magic = ((header >> 48) & 0xffff) as u16;
        let n_samples = ((header >> 32) & 0xffff) as usize;
        let n_tokens = ((header >> 16) & 0xffff) as usize;
        let n_dr = (header & 0xffff) as usize;
        debug_assert_eq!(magic, USR1_RLE_HEADER_MAGIC);
        debug_assert_eq!(n_dr, 1 + n_tokens);
        let mut tokens = Vec::with_capacity(n_tokens);
        for _ in 0..n_tokens {
            tokens.push(self.shift_dr_u64(0));
        }
        let words = rle_expand_tokens(&tokens, n_samples);
        Usr1RleUpload {
            words,
            dr_scans: 1 + n_tokens,
            raw_scans: n,
            n_tokens,
            n_samples,
        }
    }
}

/// Result of [`Tap::usr1_upload_bram_rle`]: reconstructed words + DR traffic accounting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usr1RleUpload {
    pub words: Vec<u64>,
    /// 64-bit data DR scans used for header + tokens (excludes the arm command DR).
    pub dr_scans: usize,
    /// Uncompressed upload would use this many data DRs (`n` sample words).
    pub raw_scans: usize,
    pub n_tokens: usize,
    pub n_samples: usize,
}

/// RLE-encode BRAM sample words into USR1 data tokens.
///
/// Compact token: `run_len[63:48] | value[47:0]` when `value < 2^48`.
/// Escape: `0xFFFF` run field then a full 64-bit value word (high bits set).
pub fn rle_encode_words(words: &[u64]) -> Vec<u64> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < words.len() {
        let v = words[i];
        let mut j = i + 1;
        while j < words.len() && words[j] == v && (j - i) < 0xfffe {
            j += 1;
        }
        let run = (j - i) as u16;
        if v >> 48 == 0 {
            tokens.push(((run as u64) << 48) | v);
        } else {
            tokens.push(((USR1_RLE_ESCAPE_RUN as u64) << 48) | (run as u64));
            tokens.push(v);
        }
        i = j;
    }
    tokens
}

/// Expand RLE tokens back to `n_samples` words.
pub fn rle_expand_tokens(tokens: &[u64], n_samples: usize) -> Vec<u64> {
    let mut out = Vec::with_capacity(n_samples);
    let mut i = 0usize;
    while i < tokens.len() && out.len() < n_samples {
        let t = tokens[i];
        let run_field = ((t >> 48) & 0xffff) as u16;
        if run_field == USR1_RLE_ESCAPE_RUN {
            let run = (t & 0xffff) as usize;
            let val = if i + 1 < tokens.len() {
                tokens[i + 1]
            } else {
                0
            };
            i += 2;
            for _ in 0..run.max(1) {
                if out.len() >= n_samples {
                    break;
                }
                out.push(val);
            }
        } else {
            let run = run_field.max(1) as usize;
            let val = t & 0x0000_FFFF_FFFF_FFFF;
            i += 1;
            for _ in 0..run {
                if out.len() >= n_samples {
                    break;
                }
                out.push(val);
            }
        }
    }
    while out.len() < n_samples {
        out.push(0);
    }
    out.truncate(n_samples);
    out
}

#[derive(Clone, Debug)]
pub struct SimCable {
    tap: Tap,
}

impl SimCable {
    pub fn open(dev: &Device) -> Self {
        Self { tap: Tap::new(dev) }
    }

    pub fn program(&mut self, bits: &Bitstream) -> Result<(), String> {
        self.tap.program(bits)?;
        Ok(())
    }

    pub fn program_partial(&mut self, bits: &Bitstream) -> Result<(), String> {
        self.tap.fabric.program_partial(bits)
    }

    pub fn fabric(&self) -> &Fabric {
        &self.tap.fabric
    }

    pub fn stat(&self) -> Stat {
        self.tap.fabric.stat.clone()
    }
}

pub fn hw_server_program(dev: &Device, bits: &Bitstream) -> Result<Stat, String> {
    let mut c = SimCable::open(dev);
    c.program(bits)?;
    Ok(c.stat())
}

/// Header-only / 0-byte / no-frame bitstream — never a program success.
pub fn bitstream_is_empty(bits: &Bitstream) -> bool {
    bits.frames.is_empty() || bits.packets.is_empty()
}

/// OFL / native / lab / overlay honesty gate: empty bitstream is Err, never DONE=1.
///
/// Not applied globally to Sim/`MpsseSim` fabric program paths (those may still
/// surface sim-fabric DONE on empty by design).
pub fn refuse_empty_bitstream(bits: &Bitstream) -> Result<(), String> {
    if bitstream_is_empty(bits) {
        Err(format!(
            "{ERR_CODE_EMPTY_BITSTREAM}: program: empty bitstream refused (no configured frames) — refusing DONE on empty"
        ))
    } else {
        Ok(())
    }
}

/// Gold empty-XDC counter LED waveform (`cnt[3]` over 16 user clocks).
pub const COUNTER_OVERLAY_LED: &str = "0000000111111110";

/// LED waveform from sim fabric after programming a real bitstream.
///
/// Labeled **overlay** — `step_user` + IOB sample, not board DONE / live STAT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayReport {
    pub led: String,
    pub cycles: usize,
    pub frames: usize,
    pub bytes: usize,
    pub stat: Stat,
}

impl OverlayReport {
    pub fn summary_line(&self) -> String {
        format!(
            "overlay LED={} cycles={} frames={} bytes={} STAT sim_INIT={} sim_DONE={} sim_GWE={} (overlay; not board DONE)",
            self.led,
            self.cycles,
            self.frames,
            self.bytes,
            self.stat.init as u8,
            self.stat.done as u8,
            self.stat.gwe as u8
        )
    }
}

fn overlay_iob_pads(dev: &Device, bits: &Bitstream) -> Vec<(u32, u32)> {
    let mut pads = Vec::new();
    for ((block, major, minor), word) in &bits.frames {
        if *block == helion_device::Far::IOB && *minor == 0 && (*word & 1) == 1 {
            let ix = dev.clb_x0 + u32::from(*major);
            let iy = dev.clb_y0.saturating_sub(1);
            pads.push((ix, iy));
        }
    }
    pads
}

/// Program `bits` on the sim TAP, `step_user` `cycles` times, sample the first
/// configured IOB pad. Refuses empty. Result is overlay — not board DONE.
pub fn overlay_program_led(
    dev: &Device,
    bits: &Bitstream,
    cycles: usize,
) -> Result<OverlayReport, String> {
    refuse_empty_bitstream(bits)?;
    let pads = overlay_iob_pads(dev, bits);
    if pads.is_empty() {
        return Err("overlay: bitstream has no configured IOB pad to sample".into());
    }
    let (ix, iy) = pads[0];
    let mut tap = Tap::new(dev);
    tap.program(bits)?;
    let stat = tap.read_stat();
    let mut led = String::with_capacity(cycles);
    for _ in 0..cycles {
        tap.fabric_mut().step_user();
        led.push(if tap.fabric().led_at(ix, iy) {
            '1'
        } else {
            '0'
        });
    }
    Ok(OverlayReport {
        led,
        cycles,
        frames: bits.frames.len(),
        bytes: bits.packets.len(),
        stat,
    })
}

/// helion-prog API (sim cable).
pub fn prog_sim(dev: &Device, bits: &Bitstream) -> Result<Stat, String> {
    hw_server_program(dev, bits)
}

pub fn prog_empty(dev: &Device) -> Result<Stat, String> {
    prog_sim(dev, &Bitstream::empty(dev))
}

/// Program via [`FtdiBitbangSim`] CFG_W bitbang path (sim fabric STAT/DONE only).
pub fn prog_mpsse_sim(dev: &Device, bits: &Bitstream) -> Result<Stat, String> {
    let mut bb = FtdiBitbangSim::new(dev);
    bb.open().map_err(|e| e.to_string())?;
    bb.program_bitstream(bits).map_err(|e| e.to_string())
}

/// Programming backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CableBackend {
    /// In-process TAP + fabric (helion-hw sim cable; high-level CFG_W).
    Sim,
    /// In-process FTDI bitbang harness ([`mpsse_sim`]): IR/DR + CFG_W packet shift + STAT.
    /// Sim fabric DONE only — never board/hardware DONE.
    MpsseSim,
    /// External `openFPGALoader` on PATH (USB/JTAG). Active physical path today.
    OpenFpgaLoader,
    /// Native USB path ([`HadUsbTransport`] / [`NativeFtdiMpsse`]). Persistent FTDI session when `usb-native`+device; else NotImplemented→OFL or Io.
    NativeUsb,
}

impl CableBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            CableBackend::Sim => "sim",
            CableBackend::MpsseSim => "mpsse-sim",
            CableBackend::OpenFpgaLoader => "ofl",
            CableBackend::NativeUsb => "native",
        }
    }
}

/// Error from the native USB / FTDI scaffolding (not openFPGALoader).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeUsbError {
    /// Driver / transport not built yet — callers should fall back to OFL.
    NotImplemented(&'static str),
    /// Probe / IO failure once a real driver exists.
    Io(String),
}

impl std::fmt::Display for NativeUsbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeUsbError::NotImplemented(msg) => write!(f, "native USB NotImplemented: {msg}"),
            NativeUsbError::Io(msg) => write!(f, "native USB I/O: {msg}"),
        }
    }
}

/// Helion-native USB/JTAG transport (libusb/rusb + FTDI MPSSE class).
///
/// Probe **enumeration** is available with feature `usb-native` (see [`native_usb`]).
/// [`NativeFtdiMpsse`] encodes real MPSSE opcodes for CFG_W/STAT and opens FTDI when
/// present; without `usb-native` it returns [`NativeUsbError::NotImplemented`] (OFL
/// fallback). Without a device (feature on) it returns [`NativeUsbError::Io`] — never
/// invents Helion TAP STAT / DONE.
pub trait HadUsbTransport {
    fn name(&self) -> &'static str;
    fn open_probe(&mut self) -> Result<(), NativeUsbError>;
    fn program_hbits(&mut self, path: &std::path::Path, flash: bool) -> Result<(), NativeUsbError>;
    /// Helion TAP STAT word readback over USB/JTAG, when implemented.
    fn read_stat(&mut self) -> Result<Option<u32>, NativeUsbError>;
}

/// Compatibility alias: prefers [`NativeFtdiMpsse`] (real opcode path when `usb-native`).
///
/// Kept so older call sites / docs mentioning the stub still compile. Behavior:
/// feature off → `NotImplemented` → OFL; feature on + no device → `Io` (no STAT).
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFtdiStub;

impl HadUsbTransport for NativeFtdiStub {
    fn name(&self) -> &'static str {
        "native-ftdi-stub"
    }

    fn open_probe(&mut self) -> Result<(), NativeUsbError> {
        NativeFtdiMpsse::new().open_probe()
    }

    fn program_hbits(&mut self, path: &std::path::Path, flash: bool) -> Result<(), NativeUsbError> {
        // Delegate fully — NativeFtdiMpsse::program_hbits validates empty/HBIT before open_probe.
        NativeFtdiMpsse::new().program_hbits(path, flash)
    }

    fn read_stat(&mut self) -> Result<Option<u32>, NativeUsbError> {
        NativeFtdiMpsse::new().read_stat()
    }
}

/// Try native FTDI MPSSE program ([`NativeFtdiMpsse`]).
///
/// - `usb-native` **off**: `NotImplemented` (callers fall back to OFL).
/// - `usb-native` **on**, no FTDI: `Io` (honest — never invents STAT).
/// - device present: persistent MPSSE session; Ok only after live STAT TDO DONE=1.
pub fn try_native_usb_program(path: &std::path::Path, flash: bool) -> Result<(), NativeUsbError> {
    try_native_mpsse_program(path, flash)
}

/// One known Helion HAD board / part row for OFL `-b` defaults and docs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HadBoardId {
    pub part: &'static str,
    pub idcode: u32,
    /// Suggested openFPGALoader `-b` name (Helion-local until upstreamed).
    pub ofl_board: &'static str,
    /// Common FTDI VID used on bring-up cables (heuristic, not a Helion USB ID).
    pub usb_vid: u16,
    /// Common FTDI PID (FT2232H dual = 0x6010) used on bring-up cables.
    pub usb_pid: u16,
    pub note: &'static str,
}

/// Known Helion HAD part → IDCODE / suggested `HELION_OFL_BOARD` table.
pub const HAD_KNOWN_BOARDS: &[HadBoardId] = &[
    HadBoardId {
        part: "HL10T-C32-1",
        idcode: 0x0001_1A1F,
        ofl_board: "helion_hl10t",
        usb_vid: 0x0403,
        usb_pid: 0x6010,
        note: "Helion-T bring-up part; OFL board alias Helion-local (not upstream yet); OFL TAP_readback=none (never invent Helion STAT); native MPSSE=persistent FTDI session+opcodes (Io if no FTDI; no invented STAT); mpsse-sim=sim fabric STAT only",
    },
    HadBoardId {
        part: "HL10T-DSP1",
        idcode: 0x0001_1A1F,
        ofl_board: "helion_hl10t",
        usb_vid: 0x0403,
        usb_pid: 0x6010,
        note: "Same IDCODE as HL10T-C32-1; DSP/MAC27 site variant; OFL TAP_readback=none; native MPSSE=usb-native or NotImplemented→OFL",
    },
];

/// Look up a HAD board row by part name (case-insensitive).
pub fn lookup_had_board(part: &str) -> Option<&'static HadBoardId> {
    let p = part.trim();
    HAD_KNOWN_BOARDS
        .iter()
        .find(|b| b.part.eq_ignore_ascii_case(p))
}

/// Human-readable known-id table for detect / docs.
pub fn had_board_id_table_text() -> String {
    let mut out = String::from(
        "had_board_ids (HELION_OFL_BOARD defaults; Helion-local until OFL upstream)
",
    );
    out.push_str(
        "docs: set HELION_OFL_BOARD=<ofl_board> to pass -b; HELION_OFL_BOARD=none disables -b; unset → default ofl_board for known part. HELION_OFL_CABLE / HELION_OFL_EXTRA / HELION_OFL_VERIFY (flash --verify) / HELION_OFL_DRY_RUN also apply. OFL never invents Helion TAP STAT (TAP_readback=none). Native FTDI MPSSE (--cable native, feature usb-native): open when probe present; Io if none; refuses DONE without validated STAT TDO. Use --cable mpsse-sim for sim fabric CFG_W+STAT (not board DONE).
",
    );
    for b in HAD_KNOWN_BOARDS {
        out.push_str(&format!(
            "had_board part={} idcode={:#010x} ofl_board={} usb_vid={:#06x} usb_pid={:#06x} — {}
",
            b.part, b.idcode, b.ofl_board, b.usb_vid, b.usb_pid, b.note
        ));
    }
    out.push_str(&format!(
        "native_usb: feature={} enumerate=FTDI_VID_0x0403 detect-only; program=NativeFtdiMpsse (opcodes+open; NotImplemented→OFL if feature off; Io if no device); OFL TAP_readback=none (never invent Helion STAT); mpsse_sim=bitbang+CFG_W+STAT (sim fabric DONE only; not hardware DONE)\n",
        if native_usb::feature_enabled() {
            "usb-native"
        } else {
            "off (OFL path)"
        }
    ));
    out.push_str(&native_mpsse_status_note());
    out.push('\n');
    out
}

/// Resolve openFPGALoader `-b` board name.
///
/// Precedence: `HELION_OFL_BOARD` (use `none`/`-`/empty to suppress) → else known-table
/// default for `part` → else `None` (no `-b`).
pub fn resolve_ofl_board(part: Option<&str>) -> Option<String> {
    if let Ok(board) = std::env::var("HELION_OFL_BOARD") {
        let b = board.trim();
        if b.is_empty() || b == "-" || b.eq_ignore_ascii_case("none") {
            return None;
        }
        return Some(b.to_string());
    }
    part.and_then(lookup_had_board)
        .map(|b| b.ofl_board.to_string())
        .or_else(|| part.and_then(xilinx_ofl_board).map(str::to_string))
}

/// 7-series boards Helion builds for: part prefix, openFPGALoader `-b` name,
/// and whether a Helion bitstream has been loaded and run on that board.
/// Kept out of [`HAD_KNOWN_BOARDS`], whose IDCODEs mark a TAP as a Helion HL10T.
const X7_BOARDS: &[(&str, &str, bool)] = &[
    // clg484 is the ZedBoard's package (PYNQ-Z1 and MicroZed are clg400).
    ("xc7z020clg484", "zedboard", true),
    ("xc7a35tcsg324", "arty_a7_35t", false),
    // cpg236 is also the Cmod A7-35T; Basys 3 is the board Helion lists.
    ("xc7a35tcpg236", "basys3", false),
    ("xc7a100tcsg324", "nexys_a7_100", false),
];

fn x7_board(part: &str) -> Option<&'static (&'static str, &'static str, bool)> {
    let p = part.trim().to_ascii_lowercase();
    // The IDE's short names: "xc7a35t" is the Arty A7-35T's csg324, "xc7z020"
    // the ZedBoard's clg484 (helion_targets::canonical_part).
    let p = match p.as_str() {
        "xc7a35t" => "xc7a35tcsg324".to_string(),
        "xc7z020" => "xc7z020clg484".to_string(),
        _ => p,
    };
    X7_BOARDS.iter().find(|(prefix, _, _)| p.starts_with(prefix))
}

/// openFPGALoader `-b` for a 7-series part, if Helion knows its board.
pub fn xilinx_ofl_board(part: &str) -> Option<&'static str> {
    x7_board(part).map(|b| b.1)
}

/// False for a 7-series board no Helion bitstream has been run on yet.
pub fn x7_board_hardware_tested(part: &str) -> bool {
    x7_board(part).is_some_and(|b| b.2)
}

/// Why Helion cannot program a Lattice part, with the commands that pack and
/// load `artifact` (the run's `.asc` / `.config`) outside Helion. `None` for
/// other families.
pub fn lattice_program_reason(part: &str, artifact: Option<&std::path::Path>) -> Option<String> {
    let p = part.to_ascii_lowercase();
    let (ext, cmd) = if p.starts_with("ice40") {
        ("asc", "icepack {s}.asc {s}.bin && iceprog {s}.bin")
    } else if p.starts_with("lfe5u") {
        ("config", "ecppack {s}.config {s}.bit && openFPGALoader -b ulx3s {s}.bit")
    } else {
        return None;
    };
    let stem = artifact.map_or_else(|| "top".to_string(), |a| a.with_extension("").display().to_string());
    let stem = if stem.contains(' ') { format!("\"{stem}\"") } else { stem };
    Some(format!(
        "Helion can't program {part} yet, and no Helion Lattice bitstream has been tested on a board{}. To try it yourself: {}",
        if ext == "asc" { " (iCE40 routing has a known defect, G25)" } else { "" },
        cmd.replace("{s}", &stem)
    ))
}

/// Why `helion-prog`, which loads Helion `.hbits` (HL10 parts) only, cannot
/// program `part`, naming the command that can. `None` for HL10 parts.
pub fn hbits_only_reason(part: &str, artifact: Option<&std::path::Path>) -> Option<String> {
    if part.trim().to_ascii_lowercase().starts_with("xc7") {
        let bit = artifact.map_or_else(|| "<run>/top.bit".to_string(), |a| a.display().to_string());
        return Some(format!(
            "{part} is a 7-series part and helion-prog loads Helion .hbits (HL10 parts) only. \
             Program it with `helion hw program --part {part} {bit}` or Program Device in the IDE (both use openFPGALoader)."
        ));
    }
    lattice_program_reason(part, artifact)
}

/// The build summary Helion writes next to a 7-series `.bit`
/// (`top.bit` -> `top.summary.json`, the `zedbit: summary` line).
pub fn x7_summary_path(bit: &std::path::Path) -> std::path::PathBuf {
    bit.with_extension("summary.json")
}

/// The flash gate (G19): refuse to load a `.bit` whose Helion build reported
/// negative slack. The build itself refuses unless `--ignore-timing` was
/// given, so this catches overridden builds before they reach the board,
/// where x7v's zero-delay check cannot see a timing failure. A `.bit` with
/// no summary next to it (a Vivado build, a copied file) is not Helion's
/// claim to check and loads as before.
pub fn x7_timing_gate(bit: &std::path::Path) -> Result<(), String> {
    let Ok(s) = std::fs::read_to_string(x7_summary_path(bit)) else { return Ok(()) };
    let num = |k: &str| -> Option<f64> {
        let rest = &s[s.find(&format!("\"{k}\":"))? + k.len() + 3..];
        rest[..rest.find([',', '}'])?].trim().parse().ok()
    };
    match num("slack_ns") {
        Some(slack) if slack < 0.0 => Err(format!(
            "{}: timing not met (worst slack {slack:.3} ns at {:.3} ns, {} failing endpoints); it was built with --ignore-timing and \
             can fail on the board even though x7v verify passes. Pass --ignore-timing to load it anyway",
            bit.display(),
            num("period_ns").unwrap_or(f64::NAN),
            num("failing").unwrap_or(f64::NAN)
        )),
        Some(_) => Ok(()),
        None => Err(format!("{}: unreadable slack_ns; rebuild or pass --ignore-timing", x7_summary_path(bit).display())),
    }
}

/// A copy of a 7-series `.bit` that is safe to load over a running design:
/// `CMD=SHUTDOWN`, 32 NOOPs and a fresh `RCRC` go in right after the first
/// `RCRC`. On the ZedBoard a JTAG reload with openFPGALoader does not clear
/// the PL (G87): without SHUTDOWN the new frames land in live fabric and every
/// flop keeps the previous design's value. The added `RCRC` restarts the CRC,
/// so the bitstream's own CRC checks are unchanged.
pub fn x7_bit_with_shutdown(bit: &[u8]) -> Result<Vec<u8>, String> {
    let err = |m: &str| Err(format!("x7 reload: {m}"));
    // Header: 13 fixed bytes, then keyed fields ('a'..'d' have a u16 length,
    // 'e' a u32 length followed by the configuration data).
    let mut i = 13;
    let len_at = loop {
        let Some(&key) = bit.get(i) else { return err("no 'e' field in the .bit header") };
        if key == b'e' {
            break i + 1;
        }
        let Some(n) = bit.get(i + 1..i + 3) else { return err("truncated .bit header") };
        i += 3 + usize::from(u16::from_be_bytes([n[0], n[1]]));
    };
    let Some(n) = bit.get(len_at..len_at + 4) else { return err("truncated .bit header") };
    let body = len_at + 4;
    let data_len = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
    if bit.len() - body != data_len {
        return err("data length in the header does not match the file");
    }
    let words = |ws: &[u32]| ws.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let rcrc = words(&[0x3000_8001, 0x0000_0007]);
    let sync = words(&[0xAA99_5566]);
    let Some(s) = bit[body..].windows(4).position(|w| w == sync.as_slice()) else { return err("no sync word") };
    let from = body + s;
    let Some(r) = bit[from..].windows(8).position(|w| w == rcrc.as_slice()) else { return err("no RCRC after sync") };
    let at = from + r + 8;
    let mut ins = words(&[0x3000_8001, 0x0000_000B]); // CMD = SHUTDOWN
    ins.extend(words(&[0x2000_0000; 32]));
    ins.extend(&rcrc);
    let mut out = Vec::with_capacity(bit.len() + ins.len());
    out.extend_from_slice(&bit[..len_at]);
    out.extend(((data_len + ins.len()) as u32).to_be_bytes());
    out.extend_from_slice(&bit[body..at]);
    out.extend(ins);
    out.extend_from_slice(&bit[at..]);
    Ok(out)
}

fn ofl_verify_enabled() -> bool {
    matches!(
        std::env::var("HELION_OFL_VERIFY").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes") | Ok("YES")
    )
}

/// Whether OFL `--verify` was requested. Note: OFL verify is **SPI flash only**,
/// not Helion TAP STAT readback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OflReadbackKind {
    /// No bitstream/STAT readback available over USB for Helion TAP.
    None,
    /// `openFPGALoader --verify` requested for flash (SPI content check only).
    FlashSpiVerify,
}

impl OflReadbackKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OflReadbackKind::None => "none",
            OflReadbackKind::FlashSpiVerify => "flash_spi_verify",
        }
    }
}

/// One entry from `list_cables` / `detect_boards`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CableInfo {
    pub id: String,
    pub backend: CableBackend,
    pub part_hint: String,
    pub detail: String,
}

/// Where a USB probe was discovered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsbProbeSource {
    /// `openFPGALoader --scan-usb` line.
    OpenFpgaLoader,
    /// rusb FTDI VID 0x0403 enumeration (`usb-native` feature). Detect-only.
    NativeRusb,
}

impl UsbProbeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            UsbProbeSource::OpenFpgaLoader => "ofl",
            UsbProbeSource::NativeRusb => "native-rusb",
        }
    }
}

/// USB probe row from OFL `--scan-usb` and/or optional rusb FTDI enumeration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbProbe {
    pub name: String,
    pub detail: String,
    pub source: UsbProbeSource,
}

/// Result of probing for `openFPGALoader` + optional native FTDI (rusb).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbScan {
    pub ofl_path: Option<std::path::PathBuf>,
    /// Combined OFL + native FTDI probes (detect listing).
    pub probes: Vec<UsbProbe>,
    /// Probes from rusb FTDI VID 0x0403 only (subset / parallel view).
    pub native_probes: Vec<UsbProbe>,
    pub raw: String,
    pub note: String,
    pub native_note: String,
}

/// Result of board/cable detection (honest about missing physical HAD).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetectReport {
    pub cables: Vec<CableInfo>,
    /// True when OFL and/or native rusb lists at least one USB probe (detect only — not program DONE).
    pub physical_had: bool,
    pub note: String,
    pub usb: UsbScan,
}

impl DetectReport {
    pub fn text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "detect physical_had={} cables={}\n",
            u8::from(self.physical_had),
            self.cables.len()
        ));
        out.push_str(&format!("note {}\n", self.note));
        match &self.usb.ofl_path {
            Some(p) => out.push_str(&format!("ofl path {}\n", p.display())),
            None => out.push_str("ofl path (not on PATH)\n"),
        }
        let ofl_n = self
            .usb
            .probes
            .iter()
            .filter(|p| p.source == UsbProbeSource::OpenFpgaLoader)
            .count();
        out.push_str(&format!(
            "ofl probes {ofl_n}
"
        ));
        out.push_str(&format!(
            "native_ftdi probes {} feature={}
",
            self.usb.native_probes.len(),
            if native_usb::feature_enabled() {
                "usb-native"
            } else {
                "off"
            }
        ));
        out.push_str(&format!(
            "native_note {}
",
            self.usb.native_note
        ));
        for p in &self.usb.probes {
            out.push_str(&format!(
                "probe {} source={} — {}
",
                p.name,
                p.source.as_str(),
                p.detail
            ));
        }
        for c in &self.cables {
            out.push_str(&format!(
                "cable {} backend={} part={} — {}\n",
                c.id,
                c.backend.as_str(),
                c.part_hint,
                c.detail
            ));
        }
        out.push_str(&had_board_id_table_text());
        out
    }
}

fn which_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Resolve `openFPGALoader` binary: `HELION_OPENFPGALOADER` / `HELION_OFL`, else PATH.
pub fn find_openfpgaloader() -> Option<std::path::PathBuf> {
    for key in ["HELION_OPENFPGALOADER", "HELION_OFL"] {
        if let Ok(p) = std::env::var(key) {
            let t = p.trim();
            if !t.is_empty() {
                let pb = std::path::PathBuf::from(t);
                if pb.is_file() {
                    return Some(pb);
                }
                // Still return the path so callers can report a clear missing-file error.
                return Some(pb);
            }
        }
    }
    which_on_path("openFPGALoader")
}

fn ofl_dry_run() -> bool {
    matches!(
        std::env::var("HELION_OFL_DRY_RUN").as_deref(),
        Ok("1") | Ok("true") | Ok("yes") | Ok("TRUE") | Ok("YES")
    )
}

thread_local! {
    static USB_SCAN_INVOCATIONS: Cell<u32> = const { Cell::new(0) };
}

/// How many times this thread shelled `openFPGALoader --scan-usb` / native enumerate.
/// IDE paint must not bump this every frame.
pub fn usb_scan_invocations() -> u32 {
    USB_SCAN_INVOCATIONS.with(|c| c.get())
}

/// Run `openFPGALoader --scan-usb` when available, then merge optional rusb FTDI
/// (VID 0x0403) probes from [`enumerate_ftdi`]. Never fabricates probes. Native
/// listings are detect-only and must not be treated as program DONE.
pub fn scan_usb_probes() -> UsbScan {
    USB_SCAN_INVOCATIONS.with(|c| c.set(c.get().saturating_add(1)));
    let native = enumerate_ftdi();
    let native_probes: Vec<UsbProbe> = native
        .probes
        .iter()
        .map(|d| UsbProbe {
            name: d.name(),
            detail: d.detail(),
            source: UsbProbeSource::NativeRusb,
        })
        .collect();
    let native_note = native.note.clone();

    let mut scan = scan_ofl_only(&native_probes, &native_note);

    // Merge native FTDI probes into the combined list (dedup by detail).
    for p in &native_probes {
        if !scan.probes.iter().any(|e| e.detail == p.detail) {
            scan.probes.push(p.clone());
        }
    }
    if !native_probes.is_empty() {
        eprintln!(
            "detect: native rusb FTDI VID {:#06x}: {} probe(s) (detect-only, no DONE)",
            FTDI_VID,
            native_probes.len()
        );
    }
    if !scan.native_probes.is_empty() || native_usb::feature_enabled() {
        scan.note = format!("{}; {}", scan.note.trim_end_matches('.'), scan.native_note);
    }
    scan
}

fn scan_ofl_only(native_probes: &[UsbProbe], native_note: &str) -> UsbScan {
    let Some(ofl) = find_openfpgaloader() else {
        return UsbScan {
            ofl_path: None,
            probes: Vec::new(),
            native_probes: native_probes.to_vec(),
            raw: String::new(),
            note:
                "openFPGALoader not on PATH (set HELION_OPENFPGALOADER or install openFPGALoader)"
                    .into(),
            native_note: native_note.to_string(),
        };
    };
    if !ofl.is_file() {
        return UsbScan {
            ofl_path: Some(ofl.clone()),
            probes: Vec::new(),
            native_probes: native_probes.to_vec(),
            raw: String::new(),
            note: format!("openFPGALoader path {} is not a file", ofl.display()),
            native_note: native_note.to_string(),
        };
    }
    let mut cmd = std::process::Command::new(&ofl);
    cmd.arg("--scan-usb");
    eprintln!("detect: invoking {} --scan-usb", ofl.display());
    match cmd.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let raw = format!("{stdout}{stderr}");
            let probes = parse_scan_usb_output(&raw);
            let note = if probes.is_empty() {
                if out.status.success() {
                    "openFPGALoader --scan-usb: no USB programmer found".into()
                } else {
                    format!(
                        "openFPGALoader --scan-usb exit {}: {}",
                        out.status.code().unwrap_or(-1),
                        raw.lines().next().unwrap_or("(no output)").trim()
                    )
                }
            } else {
                format!("openFPGALoader --scan-usb: {} probe(s)", probes.len())
            };
            UsbScan {
                ofl_path: Some(ofl),
                probes,
                native_probes: native_probes.to_vec(),
                raw,
                note,
                native_note: native_note.to_string(),
            }
        }
        Err(e) => UsbScan {
            ofl_path: Some(ofl),
            probes: Vec::new(),
            native_probes: native_probes.to_vec(),
            raw: String::new(),
            note: format!("failed to spawn openFPGALoader: {e}"),
            native_note: native_note.to_string(),
        },
    }
}

fn parse_scan_usb_output(raw: &str) -> Vec<UsbProbe> {
    let mut probes = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        // OFL 0.13.x prints column header + "empty"/"No USB devices found" even with 0 probes.
        // Never treat header chatter as a programmer (would falsely set physical_had).
        let skip = lower == "empty"
            || lower.starts_with("bus device")
            || lower.contains("no usb")
            || lower.contains("nothing")
            || lower.starts_with("usage")
            || lower.contains("not found")
            // Column header: "vid:pid" without a hex id.
            || (lower.contains("vid:pid") && !lower.contains("0x"));
        if skip {
            continue;
        }
        // Require a hex VID/PID (0x…) — header lines lack it; real probes and our fixtures have it.
        let has_hex_id = lower.contains("0x");
        let interesting = has_hex_id
            && (lower.contains("vid")
                || lower.contains("pid")
                || lower.contains("ftdi")
                || lower.contains("probe")
                || lower.contains("cable")
                || lower.contains("usb")
                || lower.contains(':'));
        if interesting {
            let name = t.split_whitespace().next().unwrap_or("usb").to_string();
            probes.push(UsbProbe {
                name,
                detail: t.to_string(),
                source: UsbProbeSource::OpenFpgaLoader,
            });
        }
    }
    // Dedup identical detail lines.
    probes.dedup_by(|a, b| a.detail == b.detail);
    probes
}

fn sim_cable_info() -> CableInfo {
    CableInfo {
        id: "sim0".into(),
        backend: CableBackend::Sim,
        part_hint: "HL10T-C32-1".into(),
        detail: "helion-hw sim cable (TAP CFG_W); in-process fabric".into(),
    }
}

fn mpsse_sim_cable_info() -> CableInfo {
    CableInfo {
        id: "mpsse-sim0".into(),
        backend: CableBackend::MpsseSim,
        part_hint: "HL10T-C32-1".into(),
        detail: "FTDI bitbang harness (Tap::tick): CFG_W .hbits DR + STAT; sim fabric DONE only — not board DONE".into(),
    }
}

fn ofl_cable_info(scan: &UsbScan) -> CableInfo {
    let ofl_probes: Vec<_> = scan
        .probes
        .iter()
        .filter(|p| p.source == UsbProbeSource::OpenFpgaLoader)
        .collect();
    let detail = if scan.ofl_path.is_none() {
        "openFPGALoader backend (binary not on PATH)".into()
    } else if ofl_probes.is_empty() {
        format!("openFPGALoader backend — no USB probe ({})", scan.note)
    } else {
        format!(
            "openFPGALoader backend — {} USB probe(s); {}",
            ofl_probes.len(),
            ofl_probes.first().map(|p| p.detail.as_str()).unwrap_or("")
        )
    };
    CableInfo {
        id: "ofl0".into(),
        backend: CableBackend::OpenFpgaLoader,
        part_hint: "HL10T-C32-1".into(),
        detail,
    }
}

fn native_cable_info(scan: &UsbScan) -> CableInfo {
    let enum_bit = if native_usb::feature_enabled() {
        if scan.native_probes.is_empty() {
            "rusb FTDI enumerate on (0 devices)"
        } else {
            "rusb FTDI enumerate on (probe(s) listed; detect-only)"
        }
    } else {
        "usb-native feature off"
    };
    CableInfo {
        id: "native0".into(),
        backend: CableBackend::NativeUsb,
        part_hint: "HL10T-C32-1".into(),
        detail: format!(
            "native USB ({enum_bit}); MPSSE opcodes via NativeFtdiMpsse (feature off→NotImplemented→OFL; no device→Io; never invents STAT / never DONE from enumerate alone)"
        ),
    }
}

/// List programming cables: `sim0`, `ofl0`, and `native0` (stub).
pub fn list_cables() -> Vec<CableInfo> {
    let scan = scan_usb_probes();
    vec![
        sim_cable_info(),
        mpsse_sim_cable_info(),
        ofl_cable_info(&scan),
        native_cable_info(&scan),
    ]
}

/// Detect programming targets. Sim always present; physical when OFL and/or
/// native rusb lists probes. Enumeration alone never claims program DONE.
pub fn detect_boards() -> DetectReport {
    let usb = scan_usb_probes();
    let physical_had = !usb.probes.is_empty();
    let cables = vec![
        sim_cable_info(),
        mpsse_sim_cable_info(),
        ofl_cable_info(&usb),
        native_cable_info(&usb),
    ];
    let ofl_n = usb
        .probes
        .iter()
        .filter(|p| p.source == UsbProbeSource::OpenFpgaLoader)
        .count();
    let native_n = usb.native_probes.len();
    let note = if physical_had {
        format!(
            "Physical USB probe(s) listed: ofl={ofl_n} native_ftdi={native_n} (detect only — program DONE requires OFL/sim/mpsse-sim success or validated native STAT TDO, not enumerate). OFL TAP_readback=none; native MPSSE=opcodes+open when usb-native (Io if open fails; NotImplemented→OFL if feature off). Use --cable usb|ofl|auto|native|mpsse-sim|sim."
        )
    } else if usb.ofl_path.is_some() || native_usb::feature_enabled() {
        format!(
            "No USB programmer attached. {}. Use --cable sim, or attach HAD/JTAG and retry detect.",
            usb.note
        )
    } else {
        "openFPGALoader not on PATH and usb-native off — cannot probe USB. Install openFPGALoader (or set HELION_OPENFPGALOADER) or build helion-hw with --features usb-native for FTDI enumerate + MPSSE opcode open path. Sim/mpsse-sim cables remain available (--cable sim|mpsse-sim); native without feature stays NotImplemented→OFL; with feature and no FTDI → honest Io (no invented STAT).".into()
    };
    DetectReport {
        cables,
        physical_had,
        note,
        usb,
    }
}

/// Resolve `--cable auto|sim|mpsse-sim|usb|ofl|native|sim0|mpsse-sim0|ofl0|usb0|native0`.
///
/// `auto` always selects the OFL board path (probe present → program may DONE;
/// USB=0 → program fails honestly). Never falls back to sim DONE.
pub fn resolve_cable(spec: &str) -> Result<CableInfo, String> {
    resolve_cable_from(spec, &detect_boards())
}

/// Paint-path resolve: uses a cached [`DetectReport`]. Must not shell OFL.
pub fn resolve_cable_from(spec: &str, det: &DetectReport) -> Result<CableInfo, String> {
    let s = spec.trim().to_ascii_lowercase();
    let sim = det
        .cables
        .iter()
        .find(|c| c.backend == CableBackend::Sim)
        .cloned()
        .unwrap_or_else(sim_cable_info);
    let ofl = det
        .cables
        .iter()
        .find(|c| c.backend == CableBackend::OpenFpgaLoader)
        .cloned()
        .unwrap_or_else(|| ofl_cable_info(&det.usb));
    let native = det
        .cables
        .iter()
        .find(|c| c.backend == CableBackend::NativeUsb)
        .cloned()
        .unwrap_or_else(|| native_cable_info(&det.usb));
    let mpsse = det
        .cables
        .iter()
        .find(|c| c.backend == CableBackend::MpsseSim)
        .cloned()
        .unwrap_or_else(mpsse_sim_cable_info);
    match s.as_str() {
        "" | "sim" | "sim0" => Ok(sim),
        "mpsse-sim" | "mpsse_sim" | "mpsse-sim0" | "bitbang" => Ok(mpsse),
        "usb" | "usb0" | "ofl" | "ofl0" | "openfpgaloader" => Ok(ofl),
        "native" | "native0" | "ftdi" | "libusb" => Ok(native),
        "auto" => {
            // Prefer OFL for board program. With USB=0, resolve to ofl so program
            // fails honestly (no soft-hold / no invented sim DONE). Explicit
            // --cable sim|mpsse-sim remains for in-process fabric only.
            let _ = &sim;
            Ok(ofl)
        }
        other => Err(format!(
            "unknown cable {other:?}: use --cable auto|sim|mpsse-sim|usb|ofl|native"
        )),
    }
}

/// Outcome of an openFPGALoader program attempt (never claims TAP DONE without a device).
#[derive(Clone, Debug)]
pub struct OflProgramReport {
    pub command: String,
    pub dry_run: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Board `-b` actually passed (after [`resolve_ofl_board`]), if any.
    pub board: Option<String>,
    /// Helion TAP STAT readback is never available via OFL today.
    pub tap_readback: bool,
    /// OFL `--verify` kind (SPI flash only when enabled).
    pub readback: OflReadbackKind,
    /// Parsed from OFL stdout/stderr after program (SPI verify honesty).
    pub verify_ok: Option<bool>,
    /// Short parse note (e.g. which verify phrase matched).
    pub verify_detail: String,
}

/// Parse openFPGALoader stdout/stderr for verify / done phrases.
///
/// Helion TAP `IR_STAT` is never present in OFL output — this only reflects
/// OFL's own programmer/verify messages (SPI `--verify` or generic Done).
pub fn parse_ofl_verify_output(
    stdout: &str,
    stderr: &str,
    readback: OflReadbackKind,
    exit_ok: bool,
) -> (Option<bool>, String) {
    let combined = format!("{stdout}\n{stderr}");
    let lower = combined.to_ascii_lowercase();
    // Failure phrases first (honest).
    let fail_markers = [
        "verify failed",
        "verification failed",
        "verify: fail",
        "verify error",
        "mismatch",
        "crc error",
        "done failed",
    ];
    for m in fail_markers {
        if lower.contains(m) {
            return (Some(false), format!("ofl_output contains {m:?}"));
        }
    }
    let ok_markers = [
        "verify: ok",
        "verify ok",
        "verification ok",
        "verified successfully",
        "verify success",
        "flash verified",
    ];
    for m in ok_markers {
        if lower.contains(m) {
            return (Some(true), format!("ofl_output contains {m:?}"));
        }
    }
    // Generic Done / done writing — programmer success, still not TAP STAT.
    let done_markers = ["done", "finished", "successfully"];
    let has_doneish = done_markers.iter().any(|m| lower.contains(m));
    match readback {
        OflReadbackKind::FlashSpiVerify => {
            if exit_ok {
                (
                    Some(true),
                    "HELION_OFL_VERIFY set and ofl exit 0 (no explicit verify phrase; not TAP STAT)"
                        .into(),
                )
            } else {
                (
                    Some(false),
                    "HELION_OFL_VERIFY set but ofl exit non-zero".into(),
                )
            }
        }
        OflReadbackKind::None => {
            if has_doneish && exit_ok {
                (
                    None,
                    "ofl programmer success phrase seen; TAP_readback=none STAT=(no readback)"
                        .into(),
                )
            } else if exit_ok {
                (
                    None,
                    "ofl exit 0; no verify phrase; TAP_readback=none STAT=(no readback)".into(),
                )
            } else {
                (None, "ofl exit non-zero".into())
            }
        }
    }
}

fn format_command(program: &std::path::Path, args: &[String]) -> String {
    let mut s = format!("{}", program.display());
    for a in args {
        s.push(' ');
        if a.contains(' ') {
            s.push('"');
            s.push_str(a);
            s.push('"');
        } else {
            s.push_str(a);
        }
    }
    s
}

fn build_ofl_program_args(
    bitstream: &std::path::Path,
    flash: bool,
    part: Option<&str>,
) -> (Vec<String>, Option<String>, OflReadbackKind) {
    let mut args = Vec::new();
    let board = resolve_ofl_board(part);
    if let Some(ref b) = board {
        args.push("-b".into());
        args.push(b.clone());
    } else if let Ok(cable) = std::env::var("HELION_OFL_CABLE") {
        // Cable only when no board (OFL typically wants one of -b / -c).
        let c = cable.trim();
        if !c.is_empty() {
            args.push("-c".into());
            args.push(c.to_string());
        }
    }
    // If board was set via default/env but user also set cable, append cable via EXTRA
    // or when board is set and HELION_OFL_CABLE is set, pass both (OFL accepts -b and -c).
    if board.is_some() {
        if let Ok(cable) = std::env::var("HELION_OFL_CABLE") {
            let c = cable.trim();
            if !c.is_empty() {
                args.push("-c".into());
                args.push(c.to_string());
            }
        }
    }
    if flash {
        args.push("-f".into());
    } else {
        args.push("-m".into());
    }
    // OFL `--verify` is SPI-flash only — never Helion TAP STAT. Opt-in via HELION_OFL_VERIFY.
    let readback = if flash && ofl_verify_enabled() {
        args.push("--verify".into());
        OflReadbackKind::FlashSpiVerify
    } else {
        OflReadbackKind::None
    };
    if let Ok(extra) = std::env::var("HELION_OFL_EXTRA") {
        for tok in extra.split_whitespace() {
            args.push(tok.to_string());
        }
    }
    args.push(bitstream.display().to_string());
    (args, board, readback)
}

/// Invoke openFPGALoader to program `bitstream` (`.hbits` or converted file).
///
/// Fails honestly when: OFL missing, no USB probe, dry-run, or OFL non-zero exit.
/// Does **not** invent TAP STAT DONE — caller must not claim hardware DONE on Err.
pub fn program_via_openfpgaloader(
    bitstream: &std::path::Path,
    flash: bool,
) -> Result<OflProgramReport, String> {
    program_via_openfpgaloader_for_part(bitstream, flash, None)
}

/// Like [`program_via_openfpgaloader`], applying HAD board-id defaults for `part`.
pub fn program_via_openfpgaloader_for_part(
    bitstream: &std::path::Path,
    flash: bool,
    part: Option<&str>,
) -> Result<OflProgramReport, String> {
    let ofl = find_openfpgaloader().ok_or_else(|| {
        "program: openFPGALoader not on PATH — install it or set HELION_OPENFPGALOADER; \
         or use --cable sim"
            .to_string()
    })?;
    if !ofl.is_file() {
        return Err(format!(
            "program: openFPGALoader path {} is not a file",
            ofl.display()
        ));
    }
    let scan = scan_usb_probes();
    if scan.probes.is_empty() {
        return Err(format!(
            "{ERR_CODE_USB_0}: program: no USB programmer detected — {}\n  \
             Attach HAD / JTAG cable and re-run detect, or use --cable sim",
            scan.note
        ));
    }
    if !bitstream.is_file() {
        return Err(format!(
            "program: bitstream not found: {}",
            bitstream.display()
        ));
    }
    let (args, board, readback) = build_ofl_program_args(bitstream, flash, part);
    if let Some(ref b) = board {
        eprintln!(
            "program: HELION_OFL_BOARD/default → -b {b} (Helion-local alias until OFL upstream)"
        );
    } else if let Some(p) = part {
        if let Some(row) = lookup_had_board(p) {
            eprintln!(
                "program: tip set HELION_OFL_BOARD={} for part {} (currently no -b)",
                row.ofl_board, p
            );
        }
    }
    if flash && readback == OflReadbackKind::None {
        eprintln!(
            "program: no TAP readback over USB; OFL --verify is SPI-flash only \
             (set HELION_OFL_VERIFY=1 to request flash verify)"
        );
    } else if !flash {
        eprintln!("program: no TAP STAT readback over USB (OFL SRAM path has no Helion IR_STAT)");
    }
    let command = format_command(&ofl, &args);
    eprintln!("program: invoking {command}");
    if ofl_dry_run() {
        eprintln!("program: HELION_OFL_DRY_RUN=1 — not executing (no DONE claimed)");
        return Err(format!(
            "program: dry-run only (HELION_OFL_DRY_RUN=1); would run: {command}"
        ));
    }
    // Unit tests may only drive fixture OFL scripts they wrote to the temp
    // dir: a real openFPGALoader would program whatever board is attached.
    #[cfg(test)]
    if !ofl.starts_with(std::env::temp_dir()) {
        return Err(format!(
            "program: test build refuses to program through a real openFPGALoader ({command})"
        ));
    }
    let mut cmd = std::process::Command::new(&ofl);
    cmd.args(&args);
    let out = cmd
        .output()
        .map_err(|e| format!("program: failed to spawn openFPGALoader: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !stdout.trim().is_empty() {
        eprintln!("program: ofl stdout:\n{}", stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        eprintln!("program: ofl stderr:\n{}", stderr.trim_end());
    }
    let code = out.status.code();
    if !out.status.success() {
        return Err(format!(
            "program: openFPGALoader failed (exit {}): {}\n  cmd: {command}",
            code.unwrap_or(-1),
            stderr
                .lines()
                .chain(stdout.lines())
                .find(|l| !l.trim().is_empty())
                .unwrap_or("(no output)")
                .trim()
        ));
    }
    let (verify_ok, verify_detail) = parse_ofl_verify_output(&stdout, &stderr, readback, true);
    if verify_ok == Some(false) {
        return Err(format!(
            "program: openFPGALoader exit 0 but verify parse failed ({verify_detail});              refusing DONE (no TAP STAT). cmd: {command}"
        ));
    }
    Ok(OflProgramReport {
        command,
        dry_run: false,
        exit_code: code,
        stdout,
        stderr,
        board,
        tap_readback: false,
        readback,
        verify_ok,
        verify_detail,
    })
}

/// Load `.hbits` packets and program the sim cable for `dev`.
pub fn program_packets(dev: &Device, packets: &[u8]) -> Result<(Bitstream, Stat), String> {
    if packets.is_empty() {
        return Err(format!(
            "{ERR_CODE_EMPTY_BITSTREAM}: program: empty bitstream (0 bytes)"
        ));
    }
    let bits = Bitstream::from_packets(packets)?;
    if bits.idcode != dev.idcode {
        return Err(format!(
            "program: bitstream idcode {:#010x} != device {} idcode {:#010x}",
            bits.idcode, dev.part, dev.idcode
        ));
    }
    let st = prog_sim(dev, &bits)?;
    Ok((bits, st))
}

/// Program a path to a `.hbits` file over the sim cable.
pub fn program_hbits_path(
    dev: &Device,
    path: &std::path::Path,
) -> Result<(Bitstream, Stat), String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("program: read {}: {e}", path.display()))?;
    eprintln!(
        "program: loading {} ({} bytes) onto {} via sim cable…",
        path.display(),
        bytes.len(),
        dev.part
    );
    let (bits, st) = program_packets(dev, &bytes)?;
    eprintln!(
        "program: progress CFG_W frames={} → STAT DONE={} GWE={} CRC_ERR={}",
        bits.frames.len(),
        st.done as u8,
        st.gwe as u8,
        st.crc_err as u8
    );
    Ok((bits, st))
}

/// Program `.hbits` using the resolved cable backend.
///
/// - `Sim`: in-process TAP; returns fabric STAT (DONE only after CFG_W).
/// - `OpenFpgaLoader`: requires OFL on PATH + USB probe; never returns DONE on soft-fail.
pub fn program_hbits_with_cable(
    dev: &Device,
    path: &std::path::Path,
    cable: &CableInfo,
    flash: bool,
) -> Result<ProgramOutcome, String> {
    match cable.backend {
        CableBackend::Sim => {
            let (bits, st) = program_hbits_path(dev, path)?;
            Ok(ProgramOutcome::Sim { bits, stat: st })
        }
        CableBackend::MpsseSim => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("program: read {}: {e}", path.display()))?;
            let bits = Bitstream::from_packets(&bytes)?;
            if bits.idcode != dev.idcode {
                return Err(format!(
                    "program: bitstream idcode {:#010x} != device {} idcode {:#010x}",
                    bits.idcode, dev.part, dev.idcode
                ));
            }
            eprintln!(
                "program: mpsse-sim CFG_W bitbang {} ({} bytes) → STAT readback (sim fabric only)…",
                path.display(),
                bytes.len()
            );
            let st = prog_mpsse_sim(dev, &bits)?;
            Ok(ProgramOutcome::MpsseSim { bits, stat: st })
        }
        CableBackend::NativeUsb => {
            // NativeFtdiMpsse: NotImplemented (feature off) → OFL; Io (no device /
            // unvalidated STAT) → hard error — never invent Helion TAP STAT.
            // Ok(stat_word) only after persistent-session live TDO parse with DONE=1.
            match try_native_mpsse_program_stat(path, flash) {
                Ok(stat_word) => {
                    let bytes = std::fs::metadata(path)
                        .map(|m| m.len() as usize)
                        .unwrap_or(0);
                    eprintln!(
                        "program: native MPSSE persistent session STAT={stat_word:#010x} DONE=1 (live TDO)"
                    );
                    Ok(ProgramOutcome::NativeMpsse { bytes, stat_word })
                }
                Err(NativeUsbError::NotImplemented(msg)) => {
                    eprintln!(
                        "program: native MPSSE NotImplemented → {msg}; falling back to openFPGALoader"
                    );
                    program_hbits_with_cable(
                        dev,
                        path,
                        &CableInfo {
                            id: "ofl0".into(),
                            backend: CableBackend::OpenFpgaLoader,
                            part_hint: cable.part_hint.clone(),
                            detail: "OFL fallback after native NotImplemented".into(),
                        },
                        flash,
                    )
                }
                Err(NativeUsbError::Io(msg)) => Err(format!(
                    "program: native MPSSE I/O (no invented STAT): {msg}"
                )),
            }
        }
        CableBackend::OpenFpgaLoader => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("program: read {}: {e}", path.display()))?;
            if bytes.is_empty() {
                return Err(format!(
                    "{ERR_CODE_EMPTY_BITSTREAM}: program: empty bitstream (0 bytes)"
                ));
            }
            // Validate Helion .hbits when magic matches; still pass file to OFL as-is.
            let bits = if bytes.starts_with(b"HBIT") {
                let b = Bitstream::from_packets(&bytes)?;
                if b.idcode != dev.idcode {
                    return Err(format!(
                        "program: bitstream idcode {:#010x} != device {} idcode {:#010x}",
                        b.idcode, dev.part, dev.idcode
                    ));
                }
                Some(b)
            } else {
                eprintln!(
                    "program: {} is not Helion HBIT magic — passing through to openFPGALoader",
                    path.display()
                );
                None
            };
            // Empty-frame / header-only Helion HBIT: refuse before OFL spawn (share
            // refuse_empty_bitstream with overlay/lab). Keep 0-byte check above for
            // non-HBIT / raw pass-through.
            if let Some(ref b) = bits {
                refuse_empty_bitstream(b)?;
            }
            eprintln!(
                "program: loading {} ({} bytes) onto {} via openFPGALoader ({})…",
                path.display(),
                bytes.len(),
                dev.part,
                if flash { "flash" } else { "sram" }
            );
            let ofl = program_via_openfpgaloader_for_part(path, flash, Some(dev.part.as_str()))?;
            Ok(ProgramOutcome::OpenFpgaLoader {
                bits,
                ofl,
                bytes: bytes.len(),
            })
        }
    }
}

/// Result of `program_hbits_with_cable`.
#[derive(Clone, Debug)]
pub enum ProgramOutcome {
    Sim {
        bits: Bitstream,
        stat: Stat,
    },
    /// Bitbang CFG_W + STAT via [`FtdiBitbangSim`] (sim fabric DONE — not board DONE).
    MpsseSim {
        bits: Bitstream,
        stat: Stat,
    },
    /// Native FTDI MPSSE persistent session with live STAT TDO DONE=1 (real probe).
    NativeMpsse {
        bytes: usize,
        /// Helion STAT word parsed from live TDO (bit5 DONE must be 1).
        stat_word: u32,
    },
    OpenFpgaLoader {
        bits: Option<Bitstream>,
        ofl: OflProgramReport,
        bytes: usize,
    },
}

impl ProgramOutcome {
    pub fn backend(&self) -> CableBackend {
        match self {
            ProgramOutcome::Sim { .. } => CableBackend::Sim,
            ProgramOutcome::MpsseSim { .. } => CableBackend::MpsseSim,
            ProgramOutcome::NativeMpsse { .. } => CableBackend::NativeUsb,
            ProgramOutcome::OpenFpgaLoader { .. } => CableBackend::OpenFpgaLoader,
        }
    }

    /// Human summary line for CLI / GUI.
    /// Sim / mpsse-sim report sim-fabric STAT (not board DONE).
    /// Native reports DONE only from live STAT TDO. OFL never invents TAP STAT
    /// (`TAP_readback=none`, `DONE=(no TAP STAT)` — programmer-ok is not Helion DONE).
    pub fn summary_line(&self, sub: &str, part: &str) -> String {
        match self {
            ProgramOutcome::Sim { bits, stat } => format!(
                "hw {sub} backend=sim part={part} frames={} bytes={} STAT INIT={} DONE={} EOS={} GWE={} GSR={} GTS={} CRC_ERR={} (sim fabric; not board DONE)",
                bits.frames.len(),
                bits.packets.len(),
                stat.init as u8,
                stat.done as u8,
                stat.eos as u8,
                stat.gwe as u8,
                stat.gsr as u8,
                stat.gts as u8,
                stat.crc_err as u8
            ),
            ProgramOutcome::MpsseSim { bits, stat } => format!(
                "hw {sub} backend=mpsse-sim part={part} frames={} bytes={} STAT INIT={} DONE={} EOS={} GWE={} GSR={} GTS={} CRC_ERR={} (sim fabric via bitbang CFG_W; not board DONE)",
                bits.frames.len(),
                bits.packets.len(),
                stat.init as u8,
                stat.done as u8,
                stat.eos as u8,
                stat.gwe as u8,
                stat.gsr as u8,
                stat.gts as u8,
                stat.crc_err as u8
            ),
            ProgramOutcome::NativeMpsse { bytes, stat_word } => {
                let done = u8::from((stat_word >> helion_fabric::Stat::BIT_DONE) & 1 != 0);
                format!(
                    "hw {sub} backend=native-mpsse part={part} bytes={bytes} STAT={stat_word:#010x} DONE={done} (live TDO on persistent FTDI session; board STAT)"
                )
            }
            ProgramOutcome::OpenFpgaLoader { bits, ofl, bytes } => {
                let frames = bits.as_ref().map(|b| b.frames.len()).unwrap_or(0);
                let board = ofl.board.as_deref().unwrap_or("-");
                let vok = match ofl.verify_ok {
                    Some(true) => "1",
                    Some(false) => "0",
                    None => "unknown",
                };
                format!(
                    "hw {sub} backend=ofl part={part} frames={frames} bytes={bytes} ofl_board={board} ofl_exit={} programmer_ok=1 DONE=(no TAP STAT) (no TAP readback) TAP_readback=none ofl_verify={} verify_ok={vok} verify_detail={} STAT=(no readback) cmd={}",
                    ofl.exit_code.unwrap_or(0),
                    ofl.readback.as_str(),
                    ofl.verify_detail.replace(' ', "_"),
                    ofl.command
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn x7_bit_with_shutdown_inserts_after_first_rcrc() {
        let be = |ws: &[u32]| ws.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let data = be(&[0xFFFF_FFFF, 0xAA99_5566, 0x2000_0000, 0x3000_8001, 7, 0x3001_8001, 0xDEAD_BEEF, 0x3000_8001, 7]);
        let mut bit = vec![0, 9, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0, 0, 1];
        bit.extend(b"a\0\x02x\0");
        bit.push(b'e');
        bit.extend((data.len() as u32).to_be_bytes());
        let body = bit.len();
        bit.extend(&data);
        let out = x7_bit_with_shutdown(&bit).expect("patch");
        let ins = 4 * (2 + 32 + 2);
        assert_eq!(out.len(), bit.len() + ins);
        assert_eq!(&out[body - 4..body], ((data.len() + ins) as u32).to_be_bytes());
        // Sync, NOOP, RCRC untouched; then SHUTDOWN, NOOPs, RCRC; then the rest.
        let at = body + 20;
        assert_eq!(&out[..at], &{ let mut h = bit[..body - 4].to_vec(); h.extend(((data.len() + ins) as u32).to_be_bytes()); h.extend(&data[..20]); h });
        assert_eq!(&out[at..at + 8], be(&[0x3000_8001, 0xB]));
        assert_eq!(&out[at + 8..at + 136], be(&[0x2000_0000; 32]));
        assert_eq!(&out[at + 136..at + 144], be(&[0x3000_8001, 7]));
        assert_eq!(&out[at + 144..], &data[20..]);
        assert!(x7_bit_with_shutdown(&bit[..body + 8]).is_err(), "length mismatch must be refused");
    }

    #[test]
    fn x7_timing_gate_refuses_a_negative_slack_build() {
        let dir = std::env::temp_dir().join(format!("helion-g19-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bit = dir.join("top.bit");
        assert!(x7_timing_gate(&bit).is_ok(), "no summary (a Vivado .bit): not ours to check");
        let summary = |slack: &str| format!("{{\"lut\":12.0,\"period_ns\":10.0,\"slack_ns\":{slack},\"failing\":3.0,\"endpoints\":40.0}}");
        std::fs::write(dir.join("top.summary.json"), summary("-1.37")).unwrap();
        let e = x7_timing_gate(&bit).unwrap_err();
        assert!(e.contains("-1.370") && e.contains("--ignore-timing"), "{e}");
        std::fs::write(dir.join("top.summary.json"), summary("0.25")).unwrap();
        assert!(x7_timing_gate(&bit).is_ok());
        std::fs::write(dir.join("top.summary.json"), "{\"lut\":1.0}").unwrap();
        assert!(x7_timing_gate(&bit).is_err(), "a summary without slack must not pass silently");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;
    use helion_device::Device;
    use std::path::PathBuf;
    use std::sync::Mutex;

    static OFL_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn tap_idcode_and_cfg_w_stat() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        assert_eq!(tap.read_idcode(), 0x0001_1A1F);
        let st = tap.program(&Bitstream::empty(&dev)).unwrap();
        assert!(st.init && st.done && st.eos && st.gwe);
        assert!(!st.gsr && !st.gts && !st.crc_err);
        assert_eq!(tap.ir, IR_STAT);
        assert_eq!(st.word(), helion_fabric::Stat::STARTUP_WORD);
        let mut idle = Tap::new(&dev);
        assert_eq!(idle.read_idcode(), 0x0001_1A1F);
        let rst = idle.read_stat();
        assert_eq!(rst.word(), helion_fabric::Stat::RESET_WORD);
        assert_eq!(idle.ir, IR_STAT);
        assert_ne!(rst.word(), st.word());
    }

    #[test]
    fn helion_prog_mpsse_sim_counter_cfg_w() {
        let (dev, bits) = bitgen_structural_counter();
        let cable = resolve_cable("mpsse-sim").unwrap();
        assert_eq!(cable.backend, CableBackend::MpsseSim);
        let dir = std::env::temp_dir().join("helion-mpsse-sim-counter");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("counter.hbits");
        std::fs::write(&path, &bits.packets).unwrap();
        let ok = program_hbits_with_cable(&dev, &path, &cable, false).unwrap();
        match ok {
            ProgramOutcome::MpsseSim {
                stat,
                bits: programmed,
                ..
            } => {
                assert!(stat.done);
                assert_eq!(stat.word(), helion_fabric::Stat::STARTUP_WORD);
                assert!(!programmed.frames.is_empty());
            }
            other => panic!("expected MpsseSim outcome, got {:?}", other.backend()),
        }
    }

    #[test]
    fn helion_prog_sim_empty() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let st = prog_empty(&dev).unwrap();
        assert!(st.done && st.gwe && !st.crc_err);
    }

    #[test]
    fn dfx_partial_on_sim_cable() {
        use helion_bits::{bitgen, bitgen_pblock};
        use helion_ir::{CellKind, Design, PortDir};
        use helion_pack::pack;
        use helion_place::{PlaceOpts, place_with};
        use helion_route::route;
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        fn nine(last: u64) -> Design {
            let mut d = Design::new("dfx");
            d.add_port("clk", PortDir::In);
            d.add_port("led", PortDir::Out);
            for i in 0..9u32 {
                let init = if i == 8 { last } else { 0x5555_5555_5555_5555 };
                d.add_cell(&format!("u_lut{i}"), CellKind::Lut6 { init });
                d.add_cell(&format!("u_ff{i}"), CellKind::Hff);
                d.connect("clk", &format!("u_ff{i}"), "CLK");
                d.connect(&format!("d{i}"), &format!("u_lut{i}"), "O");
                d.connect(&format!("d{i}"), &format!("u_ff{i}"), "D");
                d.connect(&format!("q{i}"), &format!("u_ff{i}"), "Q");
                d.connect(&format!("q{i}"), &format!("u_lut{i}"), "I0");
            }
            d.add_cell("u_iob", CellKind::IobOut);
            d.connect("q0", "u_iob", "I");
            d.connect("led", "u_iob", "PAD");
            d
        }
        let pa = pack(&nine(0x5555_5555_5555_5555), &dev).unwrap();
        let pb = pack(&nine(0xAAAA_AAAA_AAAA_AAAA), &dev).unwrap();
        let pla = place_with(
            &pa,
            &dev,
            PlaceOpts {
                timing_weight: 0.75, seed: 0 },
        )
        .unwrap();
        let plb = place_with(
            &pb,
            &dev,
            PlaceOpts {
                timing_weight: 0.75, seed: 0 },
        )
        .unwrap();
        let ra = route(&pla, &dev).unwrap();
        let rb = route(&plb, &dev).unwrap();
        let full_a = bitgen(&dev, &ra).unwrap();
        let (rx, ry) = (pla.lutff_sites[8].0.x, pla.lutff_sites[8].0.y);
        let (sx, sy) = (pla.lutff_sites[0].0.x, pla.lutff_sites[0].0.y);
        let partial = bitgen_pblock(&dev, &rb, &[(rx, ry)]).unwrap();
        let mut cable = SimCable::open(&dev);
        cable.program(&full_a).unwrap();
        let st_maj = dev.clb_major(sx, sy).unwrap();
        let before = cable
            .fabric()
            .frame_word(helion_device::Far::CLB_IO_CLK, st_maj, 0);
        cable.program_partial(&partial).unwrap();
        let after = cable
            .fabric()
            .frame_word(helion_device::Far::CLB_IO_CLK, st_maj, 0);
        assert_eq!(
            before, after,
            "sim cable partial must not touch static frames"
        );
        assert_eq!(cable.fabric().lut_init(rx, ry, 0), 0xAAAA_AAAA_AAAA_AAAA);
        assert!(cable.stat().done);
    }

    #[test]
    fn detect_lists_sim_and_ofl_backends() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            std::env::remove_var("HELION_OFL");
            std::env::remove_var("HELION_OPENFPGALOADER");
            std::env::remove_var("HELION_OFL_DRY_RUN");
            std::env::remove_var("HELION_OFL_BOARD");
        }
        let d = detect_boards();
        assert!(
            d.cables.iter().any(|c| c.backend == CableBackend::Sim),
            "sim must always be listed"
        );
        assert!(
            d.cables
                .iter()
                .any(|c| c.backend == CableBackend::OpenFpgaLoader),
            "ofl/usb backend must be advertised"
        );
        assert!(
            d.cables
                .iter()
                .any(|c| c.backend == CableBackend::NativeUsb),
            "native USB stub must be advertised"
        );
        assert!(
            d.cables.iter().any(|c| c.backend == CableBackend::MpsseSim),
            "mpsse-sim CFG_W bitbang cable must be advertised"
        );
        assert!(d.text().contains("physical_had="));
        assert!(d.text().contains("had_board_ids"));
        assert!(d.text().contains("helion_hl10t"));
        assert!(d.text().contains("native_usb: feature="));
        assert!(d.text().contains("native_ftdi probes"));
        assert!(resolve_cable("sim").is_ok());
        assert!(resolve_cable("usb").is_ok());
        assert!(resolve_cable("ofl").is_ok());
        assert!(resolve_cable("native").is_ok());
        assert!(resolve_cable("auto").is_ok());
        assert!(resolve_cable("nope").is_err());
        // Without a real USB probe (typical CI), physical_had is false.
        if d.usb.probes.is_empty() {
            assert!(!d.physical_had);
            let auto = resolve_cable("auto").unwrap();
            // USB=0: auto stays on OFL so program refuses DONE (never invents sim DONE).
            assert_eq!(auto.backend, CableBackend::OpenFpgaLoader);
        }
    }

    #[test]
    fn cached_cable_resolve_does_not_reshell_ofl() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let n0 = usb_scan_invocations();
        let det = detect_boards();
        let n1 = usb_scan_invocations();
        assert!(n1 > n0, "detect_boards must scan USB/OFL once");
        let cable = resolve_cable_from("auto", &det).expect("auto cable");
        assert_eq!(
            usb_scan_invocations(),
            n1,
            "IDE paint path must not shell openFPGALoader again (got {})",
            usb_scan_invocations()
        );
        assert_eq!(cable.backend, CableBackend::OpenFpgaLoader);
    }

    #[test]
    fn backend_selection_auto_prefers_ofl_when_probes() {
        // Auto always OFL (USB=0 → honest program fail; probes → OFL program).
        let usb = resolve_cable("usb0").unwrap();
        assert_eq!(usb.backend, CableBackend::OpenFpgaLoader);
        assert_eq!(usb.id, "ofl0");
        let auto = resolve_cable("auto").unwrap();
        assert_eq!(auto.backend, CableBackend::OpenFpgaLoader);
    }

    #[test]
    fn auto_usb0_program_refuses_done_no_soft_hold() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-auto-usb0");
        let _ = std::fs::create_dir_all(&dir);
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let bits_path = dir.join("counter.hbits");
        std::fs::write(&bits_path, &Bitstream::empty(&dev).packets).unwrap();
        // Ensure real OFL on PATH is used (or missing → still honest refuse).
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
        unsafe {
            std::env::remove_var("HELION_OFL_DRY_RUN");
        }
        let cable = resolve_cable("auto").unwrap();
        assert_eq!(cable.backend, CableBackend::OpenFpgaLoader);
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains(ERR_CODE_EMPTY_BITSTREAM),
            "empty Bitstream fixture must refuse EMPTY only, got: {err}"
        );
        assert!(
            err.contains("empty bitstream refused") || err.contains("refusing DONE on empty"),
            "empty-frame must honest-fail, got: {err}"
        );
        assert!(!err.contains("DONE=1"), "must not invent DONE: {err}");
        assert!(
            !err.to_ascii_lowercase().contains("soft-hold"),
            "must not soft-hold: {err}"
        );
    }

    #[test]
    fn auto_usb0_nonempty_structural_counter_refuses_usb_0() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-auto-usb0-counter");
        let _ = std::fs::create_dir_all(&dir);
        let (dev, bits) = bitgen_structural_counter();
        assert!(!bitstream_is_empty(&bits), "counter must be non-empty");
        let bits_path = dir.join("counter.hbits");
        std::fs::write(&bits_path, &bits.packets).unwrap();
        // Hermetic USB=0: a fixture openFPGALoader whose --scan-usb lists no
        // probe (real ones depend on the host: absent on CI, a cable on a
        // bench). Test builds also hide native FTDI enumeration.
        #[cfg(not(unix))]
        {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fake = dir.join("fake-ofl-usb0");
            std::fs::write(
                &fake,
                "#!/bin/sh\nif [ \"$1\" = \"--scan-usb\" ]; then echo 'empty'; exit 0; fi\necho should-not-run; exit 3\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            unsafe {
                std::env::set_var("HELION_OPENFPGALOADER", &fake);
            }
        }
        unsafe {
            std::env::remove_var("HELION_OFL_DRY_RUN");
        }
        let cable = resolve_cable("auto").unwrap();
        assert_eq!(cable.backend, CableBackend::OpenFpgaLoader);
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
        assert!(
            err.contains(ERR_CODE_USB_0),
            "non-empty + USB=0 must refuse USB_0 only, got: {err}"
        );
        assert!(
            !err.contains(ERR_CODE_EMPTY_BITSTREAM),
            "must not mis-tag non-empty as EMPTY: {err}"
        );
        assert!(!err.contains("DONE=1"), "must not invent DONE: {err}");
        assert!(
            !err.to_ascii_lowercase().contains("soft-hold"),
            "must not soft-hold: {err}"
        );
    }

    #[test]
    fn ofl_program_fails_honestly_without_device_or_binary() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-ofl-test");
        let _ = std::fs::create_dir_all(&dir);
        let bits_path = dir.join("counter.hbits");
        // Non-empty HBIT so we reach OFL spawn / missing-binary path (empty frames refuse earlier).
        let (dev, bits) = bitgen_structural_counter();
        std::fs::write(&bits_path, &bits.packets).unwrap();

        // Point at a missing binary → PATH-style error (no DONE).
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", dir.join("missing-openFPGALoader"));
        }
        let cable = resolve_cable("ofl").unwrap();
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains("openFPGALoader") || err.contains("not a file") || err.contains("no USB"),
            "honest error, got: {err}"
        );
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    #[test]
    fn ofl_dry_run_logs_and_refuses_done() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-ofl-dry");
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-ofl");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Fake OFL: --scan-usb prints a probe line; program args echo ok.
            std::fs::write(
                &fake,
                "#!/bin/sh\nif [ \"$1\" = \"--scan-usb\" ]; then echo 'FTDI probe vid=0x0403 pid=0x6010'; exit 0; fi\necho ofl-ok; exit 0\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            // Skip dry-run spawn test on non-unix CI shapes.
            return;
        }
        let (dev, bits) = bitgen_structural_counter();
        let bits_path = dir.join("t.hbits");
        std::fs::write(&bits_path, &bits.packets).unwrap();
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", &fake);
        }
        unsafe {
            std::env::set_var("HELION_OFL_DRY_RUN", "1");
        }
        let cable = resolve_cable("usb").unwrap();
        assert_eq!(cable.backend, CableBackend::OpenFpgaLoader);
        let det = detect_boards();
        assert!(det.physical_had, "fake --scan-usb must enumerate a probe");
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains("dry-run") || err.contains("HELION_OFL_DRY_RUN"),
            "{err}"
        );
        unsafe {
            std::env::remove_var("HELION_OFL_DRY_RUN");
        }
        // Real invoke with fake OFL that succeeds.
        let ok = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap();
        match ok {
            ProgramOutcome::OpenFpgaLoader { ofl, .. } => {
                assert_eq!(ofl.exit_code, Some(0));
                assert!(ofl.command.contains("fake-ofl") || ofl.command.contains("-m"));
            }
            ProgramOutcome::Sim { .. }
            | ProgramOutcome::MpsseSim { .. }
            | ProgramOutcome::NativeMpsse { .. } => panic!("expected ofl backend"),
        }
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    #[test]
    fn program_packets_roundtrip_empty_hbits() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let empty = Bitstream::empty(&dev);
        let (bits, st) = program_packets(&dev, &empty.packets).unwrap();
        assert_eq!(bits.idcode, dev.idcode);
        assert!(st.done && st.gwe && !st.crc_err);
    }

    #[test]
    fn had_board_id_helpers_and_ofl_board_defaults() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = lookup_had_board("HL10T-C32-1").expect("T part");
        assert_eq!(t.idcode, 0x0001_1A1F);
        assert_eq!(t.ofl_board, "helion_hl10t");
        let dsp = lookup_had_board("HL10T-DSP1").expect("DSP part");
        assert_eq!(dsp.idcode, t.idcode);
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        assert_eq!(
            resolve_ofl_board(Some("HL10T-C32-1")).as_deref(),
            Some("helion_hl10t")
        );
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "none");
        }
        assert_eq!(resolve_ofl_board(Some("HL10T-C32-1")), None);
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "custom_had");
        }
        assert_eq!(
            resolve_ofl_board(Some("HL10T-C32-1")).as_deref(),
            Some("custom_had")
        );
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        let table = had_board_id_table_text();
        assert!(table.contains("HELION_OFL_BOARD"));
        assert!(table.contains("0x00011a1f") || table.contains("0x00011A1F"));
    }

    #[test]
    fn native_usb_stub_not_implemented_falls_back_to_ofl() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-native-fallback");
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-ofl");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &fake,
                "#!/bin/sh\nif [ \"$1\" = \"--scan-usb\" ]; then echo 'FTDI probe vid=0x0403 pid=0x6010'; exit 0; fi\necho ofl-ok; exit 0\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            return;
        }
        let (dev, bits) = bitgen_structural_counter();
        let bits_path = dir.join("t.hbits");
        std::fs::write(&bits_path, &bits.packets).unwrap();
        let empty_path = dir.join("empty-frames.hbits");
        std::fs::write(&empty_path, &Bitstream::empty(&dev).packets).unwrap();
        // Non-empty path: empty-gate must not fire before open_probe / NotImplemented.
        let err = try_native_usb_program(&bits_path, false).unwrap_err();
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", &fake);
        }
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "none");
        } // keep cmd simple for assert
        let cable = resolve_cable("native").unwrap();
        assert_eq!(cable.backend, CableBackend::NativeUsb);
        if usb_native_feature_enabled() {
            // Feature on + no FTDI → honest Io (no OFL fallback, no invented STAT).
            assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
            let e = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
            assert!(e.contains(ERR_CODE_USB_0), "stable USB=0 code missing: {e}");
            assert!(
                e.contains("native MPSSE") || e.contains("I/O") || e.contains("no FTDI"),
                "{e}"
            );
            assert!(!e.contains("DONE=1"), "{e}");
        } else {
            assert!(matches!(err, NativeUsbError::NotImplemented(_)), "{err:?}");
            // Empty-frame HBIT must refuse before OFL soft-success (even via native→OFL).
            let empty_err = program_hbits_with_cable(&dev, &empty_path, &cable, false).unwrap_err();
            assert!(
                empty_err.contains(ERR_CODE_EMPTY_BITSTREAM),
                "stable empty code missing: {empty_err}"
            );
            assert!(
                empty_err.contains("empty bitstream refused")
                    || empty_err.contains("refusing DONE on empty"),
                "{empty_err}"
            );
            assert!(!empty_err.contains("DONE=1"), "{empty_err}");
            let ok = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap();
            match ok {
                ProgramOutcome::OpenFpgaLoader { ofl, .. } => {
                    assert_eq!(ofl.exit_code, Some(0));
                    assert!(!ofl.tap_readback);
                    assert_eq!(ofl.readback, OflReadbackKind::None);
                    let line = ProgramOutcome::OpenFpgaLoader {
                        bits: None,
                        ofl: ofl.clone(),
                        bytes: 0,
                    }
                    .summary_line("program", &dev.part);
                    assert!(line.contains("no TAP readback"), "{line}");
                    assert!(line.contains("TAP_readback=none"), "{line}");
                    assert!(line.contains("STAT=(no readback)"), "{line}");
                    assert!(
                        line.contains("DONE=(no TAP STAT)"),
                        "OFL must not invent TAP DONE: {line}"
                    );
                    assert!(
                        !line.contains("DONE=1"),
                        "OFL programmer-ok is not live STAT DONE: {line}"
                    );
                }
                ProgramOutcome::Sim { .. }
                | ProgramOutcome::MpsseSim { .. }
                | ProgramOutcome::NativeMpsse { .. } => {
                    panic!("expected OFL fallback from native NotImplemented")
                }
            }
        }
        // Flash + HELION_OFL_VERIFY should request --verify (still not TAP readback).
        unsafe {
            std::env::set_var("HELION_OFL_VERIFY", "1");
        }
        let ofl_cable = resolve_cable("ofl").unwrap();
        let flash_ok = program_hbits_with_cable(&dev, &bits_path, &ofl_cable, true).unwrap();
        match flash_ok {
            ProgramOutcome::OpenFpgaLoader { ofl, .. } => {
                assert!(ofl.command.contains("--verify"), "{}", ofl.command);
                assert_eq!(ofl.readback, OflReadbackKind::FlashSpiVerify);
                assert!(!ofl.tap_readback);
            }
            ProgramOutcome::Sim { .. }
            | ProgramOutcome::MpsseSim { .. }
            | ProgramOutcome::NativeMpsse { .. } => panic!("expected ofl"),
        }
        unsafe {
            std::env::remove_var("HELION_OFL_VERIFY");
        }
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    #[test]
    fn parse_ofl_verify_output_honesty() {
        let (ok, detail) = parse_ofl_verify_output(
            "Write done\nVerify: OK\n",
            "",
            OflReadbackKind::FlashSpiVerify,
            true,
        );
        assert_eq!(ok, Some(true), "{detail}");
        assert!(detail.to_ascii_lowercase().contains("verify"), "{detail}");

        let (bad, detail) = parse_ofl_verify_output(
            "Verify failed: mismatch at 0x10\n",
            "",
            OflReadbackKind::FlashSpiVerify,
            true,
        );
        assert_eq!(bad, Some(false), "{detail}");

        let (none_v, detail) = parse_ofl_verify_output("Done\n", "", OflReadbackKind::None, true);
        assert_eq!(none_v, None, "{detail}");
        assert!(detail.contains("TAP_readback=none"), "{detail}");
    }

    #[test]
    fn native_ftdi_enumerate_detect_only_no_done_claim() {
        let scan = enumerate_ftdi();
        assert_eq!(scan.feature_enabled, usb_native_feature_enabled());
        let usb = scan_usb_probes();
        assert_eq!(usb.native_probes.len(), scan.probes.len());
        for p in &usb.native_probes {
            assert_eq!(p.source, UsbProbeSource::NativeRusb);
            assert!(p.detail.contains("detect-only"), "{}", p.detail);
            assert!(!p.detail.to_ascii_lowercase().contains("done=1"));
        }
        let det = detect_boards();
        assert!(det.text().contains("native_ftdi probes"));
        assert!(det.text().contains("native_note"));
        if !usb.native_probes.is_empty() {
            assert!(det.physical_had);
            assert!(
                det.note.contains("detect only") || det.note.contains("detect-only"),
                "{}",
                det.note
            );
        }
        // Non-empty so empty-gate does not fire before open_probe / NotImplemented.
        let dir = std::env::temp_dir().join("helion-native-detect-honesty");
        let _ = std::fs::create_dir_all(&dir);
        let nonzero = dir.join("nonzero.bin");
        std::fs::write(&nonzero, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let err = try_native_usb_program(&nonzero, false).unwrap_err();
        assert!(
            matches!(
                err,
                NativeUsbError::NotImplemented(_) | NativeUsbError::Io(_)
            ),
            "{err:?}"
        );
        if usb_native_feature_enabled() {
            assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
        } else {
            assert!(matches!(err, NativeUsbError::NotImplemented(_)), "{err:?}");
        }
    }

    #[test]
    fn native_mpsse_opcode_path_and_honesty_gate() {
        // Opcode encoder exists without hardware.
        let ops = NativeFtdiMpsse::encode_read_stat();
        assert!(ops.contains(&MPSSE_SET_CLK_DIVISOR));
        assert!(ops.contains(&MPSSE_CLK_TMS_OUT_NEG_LSB));
        assert!(native_mpsse_status_note().contains("native_mpsse"));

        // Non-empty for open_probe honesty; empty-frame path covered separately below.
        let dir = std::env::temp_dir().join("helion-native-mpsse-io");
        let _ = std::fs::create_dir_all(&dir);
        let nonzero = dir.join("nonzero.bin");
        std::fs::write(&nonzero, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let err = try_native_usb_program(&nonzero, false).unwrap_err();
        if usb_native_feature_enabled() {
            assert!(
                matches!(err, NativeUsbError::Io(_)),
                "usb-native + no FTDI → Io, got {err:?}"
            );
            // Explicit --cable native: empty-frame HBIT refuses before open (no invented STAT).
            let dev = Device::load_part("HL10T-C32-1").unwrap();
            let bits_path = dir.join("t.hbits");
            std::fs::write(&bits_path, &Bitstream::empty(&dev).packets).unwrap();
            let cable = resolve_cable("native").unwrap();
            let e = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
            assert!(
                e.contains(ERR_CODE_EMPTY_BITSTREAM),
                "empty-frame HBIT must refuse EMPTY only, got: {e}"
            );
            assert!(
                e.contains("empty bitstream refused") || e.contains("refusing DONE on empty"),
                "{e}"
            );
            assert!(!e.to_ascii_lowercase().contains("done=1"));
        } else {
            assert!(
                matches!(err, NativeUsbError::NotImplemented(_)),
                "feature off → NotImplemented→OFL, got {err:?}"
            );
        }
        let table = had_board_id_table_text();
        assert!(table.contains("NativeFtdiMpsse") || table.contains("native_mpsse"));
        assert!(table.contains("TAP_readback=none"));
    }

    #[test]
    fn ofl_had_cable_notes_surface_board_alias() {
        let table = had_board_id_table_text();
        assert!(table.contains("helion_hl10t"));
        assert!(table.contains("HELION_OFL_BOARD"));
        assert!(table.contains("HELION_OFL_VERIFY") || table.contains("TAP_readback=none"));
        let det = detect_boards();
        assert!(det.text().contains("helion_hl10t"));
        assert!(
            det.text().contains("native_mpsse")
                || det.text().contains("NativeFtdiMpsse")
                || det.text().contains("native_usb")
        );
    }

    #[test]
    fn ofl_verify_parse_refuses_done_on_verify_fail_phrase() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-ofl-verify-fail");
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-ofl");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &fake,
                "#!/bin/sh\nif [ \"$1\" = \"--scan-usb\" ]; then echo 'FTDI probe vid=0x0403 pid=0x6010'; exit 0; fi\necho 'Verify failed: mismatch'; exit 0\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            return;
        }
        let (dev, bits) = bitgen_structural_counter();
        let bits_path = dir.join("t.hbits");
        std::fs::write(&bits_path, &bits.packets).unwrap();
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", &fake);
        }
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "none");
        }
        let cable = resolve_cable("ofl").unwrap();
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains("verify") || err.contains("refusing DONE"),
            "{err}"
        );
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    /// Load fixture OFL logs from `fixtures/ofl/` — honest TAP_readback=none; never invent Helion STAT.
    fn load_ofl_fixture(name: &str) -> String {
        let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.push("fixtures/ofl");
        p.push(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
    }

    #[test]
    fn ofl_fixture_logs_verify_and_tap_readback_none() {
        // SRAM Done → programmer success phrase, but TAP_readback=none / verify_ok=None
        let sram = load_ofl_fixture("sram_done_no_verify.txt");
        let (v, detail) = parse_ofl_verify_output(&sram, "", OflReadbackKind::None, true);
        assert_eq!(v, None, "{detail}");
        assert!(detail.contains("TAP_readback=none"), "{detail}");
        assert!(!detail.to_ascii_lowercase().contains("stat=0x"), "{detail}");

        let vok = load_ofl_fixture("flash_verify_ok.txt");
        let (v, detail) = parse_ofl_verify_output(&vok, "", OflReadbackKind::FlashSpiVerify, true);
        assert_eq!(v, Some(true), "{detail}");
        assert!(detail.to_ascii_lowercase().contains("verify"), "{detail}");

        let vfail = load_ofl_fixture("flash_verify_fail.txt");
        let (v, detail) =
            parse_ofl_verify_output(&vfail, "", OflReadbackKind::FlashSpiVerify, true);
        assert_eq!(v, Some(false), "{detail}");

        let generic = load_ofl_fixture("programmer_ok_generic.txt");
        let (v, detail) = parse_ofl_verify_output(&generic, "", OflReadbackKind::None, true);
        assert_eq!(
            v, None,
            "generic Done must not invent SPI verify or Helion STAT: {detail}"
        );
        assert!(detail.contains("TAP_readback=none"), "{detail}");

        let crc = load_ofl_fixture("crc_error.txt");
        let (v, detail) = parse_ofl_verify_output(&crc, "", OflReadbackKind::None, false);
        assert!(v == Some(false) || v.is_none(), "{detail}");
        // Failure markers should win when present
        let (v2, d2) = parse_ofl_verify_output(&crc, "", OflReadbackKind::FlashSpiVerify, true);
        assert_eq!(v2, Some(false), "{d2}");

        // Dry-run fixture is documentation-only — parser still must not invent STAT
        let dry = load_ofl_fixture("dry_run_would_run.txt");
        let (v, detail) = parse_ofl_verify_output(&dry, "", OflReadbackKind::None, false);
        assert_eq!(v, None, "{detail}");
        assert!(!dry.to_ascii_lowercase().contains("done=1"));
        let _ = detail;
    }

    #[test]
    fn ofl_dry_run_env_still_refuses_done_with_fixture_binary() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-ofl-dry-fixture");
        let _ = std::fs::create_dir_all(&dir);
        let fake = dir.join("fake-ofl");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &fake,
                "#!/bin/sh\nif [ \"$1\" = \"--scan-usb\" ]; then echo 'FTDI probe vid=0x0403 pid=0x6010'; exit 0; fi\necho should-not-run; exit 0\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            return;
        }
        let (dev, bits) = bitgen_structural_counter();
        let bits_path = dir.join("t.hbits");
        std::fs::write(&bits_path, &bits.packets).unwrap();
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", &fake);
        }
        unsafe {
            std::env::set_var("HELION_OFL_DRY_RUN", "1");
        }
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "none");
        }
        let cable = resolve_cable("ofl").unwrap();
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains("dry-run") || err.contains("HELION_OFL_DRY_RUN"),
            "{err}"
        );
        assert!(!err.to_ascii_lowercase().contains("done=1"));
        unsafe {
            std::env::remove_var("HELION_OFL_DRY_RUN");
        }
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    #[test]
    fn ofl_scan_usb_empty_header_is_zero_probes() {
        // Real OFL 0.13.x empty output (Debian package) — header must not count as a probe.
        let raw = load_ofl_fixture("scan_usb_empty.txt");
        let probes = parse_scan_usb_output(&raw);
        assert!(
            probes.is_empty(),
            "header/empty chatter must not invent probes: {probes:?}"
        );
        let one = load_ofl_fixture("scan_usb_one_ftdi.txt");
        let probes = parse_scan_usb_output(&one);
        assert_eq!(probes.len(), 1, "{probes:?}");
        assert!(probes[0].detail.contains("0x0403"), "{probes:?}");
        assert_eq!(probes[0].source, UsbProbeSource::OpenFpgaLoader);
        // Fake line without 0x must still be ignored
        let junk =
            "Bus device vid:pid       probe type      manufacturer serial               product\n";
        assert!(parse_scan_usb_output(junk).is_empty());
    }

    /// When real `openFPGALoader` is on PATH (box apt install): detect sees binary, 0 probes, no DONE.
    #[test]
    fn ofl_real_binary_on_path_detect_zero_probes_no_done() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Clear overrides so PATH / system OFL is used when present.
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
            std::env::remove_var("HELION_OFL");
            std::env::remove_var("HELION_OFL_DRY_RUN");
            std::env::remove_var("HELION_OFL_BOARD");
        }
        let Some(ofl) = find_openfpgaloader() else {
            // CI without OFL — skip (install is box-local).
            return;
        };
        assert!(ofl.is_file(), "{}", ofl.display());
        let scan = scan_usb_probes();
        assert_eq!(scan.ofl_path.as_deref(), Some(ofl.as_path()));
        let ofl_n = scan
            .probes
            .iter()
            .filter(|p| p.source == UsbProbeSource::OpenFpgaLoader)
            .count();
        // This Linux box has no FTDI; after header fix, OFL probes must be 0.
        // If a real probe appears in future CI, still never claim DONE from detect alone.
        let det = detect_boards();
        assert!(det.text().contains("ofl path") || det.text().contains("ofl probes"));
        assert!(
            !det.text().to_ascii_lowercase().contains("done=1"),
            "detect must not claim DONE: {}",
            det.text()
        );
        if ofl_n == 0 {
            assert!(!det.physical_had, "0 OFL probes → physical_had false");
            let note = scan.note.to_ascii_lowercase();
            assert!(
                note.contains("no usb") || note.contains("0 probe") || ofl_n == 0,
                "note={}",
                scan.note
            );
            let (dev, bits) = bitgen_structural_counter();
            let dir = std::env::temp_dir().join("helion-ofl-real-bin");
            let _ = std::fs::create_dir_all(&dir);
            let bits_path = dir.join("t.hbits");
            std::fs::write(&bits_path, &bits.packets).unwrap();
            let cable = resolve_cable("ofl").unwrap();
            let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
            assert!(
                err.contains(ERR_CODE_USB_0),
                "stable USB=0 code missing: {err}"
            );
            assert!(
                err.contains("no USB") || err.contains("programmer"),
                "honest refuse without probe: {err}"
            );
            assert!(!err.to_ascii_lowercase().contains("done=1"));
            // Dry-run with no probe still refuses before spawn (no DONE).
            unsafe {
                std::env::set_var("HELION_OFL_DRY_RUN", "1");
            }
            let err2 = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
            assert!(
                err2.contains("no USB")
                    || err2.contains("dry-run")
                    || err2.contains("HELION_OFL_DRY_RUN"),
                "{err2}"
            );
            unsafe {
                std::env::remove_var("HELION_OFL_DRY_RUN");
            }
        }
    }

    #[test]
    fn ofl_fixture_scan_and_verify_never_invent_helion_stat() {
        let _doc = load_ofl_fixture("box_ofl_installed_no_probe.txt");
        assert!(_doc.contains("TAP_readback=none"));
        // Cross-check: SRAM/generic still TAP_readback=none
        for name in [
            "sram_done_no_verify.txt",
            "programmer_ok_generic.txt",
            "dry_run_would_run.txt",
        ] {
            let body = load_ofl_fixture(name);
            let (v, detail) = parse_ofl_verify_output(&body, "", OflReadbackKind::None, true);
            assert_eq!(v, None, "{name}: {detail}");
            if detail.contains("TAP_readback") {
                assert!(detail.contains("TAP_readback=none"), "{name}: {detail}");
            }
            assert!(!body.to_ascii_lowercase().contains("stat=0x"));
            assert!(!detail.to_ascii_lowercase().contains("stat=0x"));
        }
    }

    #[test]
    fn native_mpsse_and_ofl_honesty_coexist_on_box() {
        // usb-native on + 0 FTDI → Io; OFL on PATH + 0 probes → no USB; neither invents STAT.
        // Non-empty so empty-gate does not fire before open_probe / NotImplemented.
        let dir = std::env::temp_dir().join("helion-native-ofl-coexist");
        let _ = std::fs::create_dir_all(&dir);
        let nonzero = dir.join("nonzero.bin");
        std::fs::write(&nonzero, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let native_err = try_native_usb_program(&nonzero, false);
        if usb_native_feature_enabled() {
            assert!(
                matches!(native_err, Err(NativeUsbError::Io(_))),
                "{native_err:?}"
            );
        } else {
            assert!(
                matches!(native_err, Err(NativeUsbError::NotImplemented(_))),
                "{native_err:?}"
            );
        }
        let det = detect_boards();
        assert!(det.text().contains("TAP_readback=none") || det.text().contains("never invent"));
        assert!(
            !det.text()
                .to_ascii_lowercase()
                .contains("done=1 from enumerate")
        );
        let _ = native_err;
    }

    #[test]
    fn lattice_parts_get_the_external_pack_and_load_commands() {
        let ice = lattice_program_reason("ice40-hx8k", Some(std::path::Path::new("/r/blinky.asc"))).unwrap();
        assert!(ice.contains("icepack /r/blinky.asc /r/blinky.bin && iceprog /r/blinky.bin") && ice.contains("G25"), "{ice}");
        let ecp = lattice_program_reason("LFE5U-85F", None).unwrap();
        assert!(ecp.contains("ecppack top.config top.bit && openFPGALoader -b ulx3s top.bit"), "{ecp}");
        assert!(lattice_program_reason("xc7z020clg484-1", None).is_none());
    }

    #[test]
    fn helion_prog_names_the_tool_for_non_hbits_parts() {
        let x7 = hbits_only_reason("xc7z020clg484-1", Some(std::path::Path::new("r/top.bit"))).unwrap();
        assert!(x7.contains("helion hw program --part xc7z020clg484-1 r/top.bit"), "{x7}");
        assert!(hbits_only_reason("ice40-hx8k", None).unwrap().contains("iceprog"));
        assert!(hbits_only_reason("HL10T-C32-1", None).is_none());
    }

    #[test]
    fn had_board_lookup_and_ofl_board_resolve() {
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        let row = lookup_had_board("hl10t-c32-1").expect("case-insensitive HAD lookup");
        assert_eq!(row.part, "HL10T-C32-1");
        assert_eq!(row.idcode, 0x0001_1A1F);
        assert_eq!(row.ofl_board, "helion_hl10t");
        assert_eq!(row.usb_vid, 0x0403);
        assert_eq!(row.usb_pid, 0x6010);
        assert!(lookup_had_board("no-such-part").is_none());
        // The ZedBoard's part loads with `-b zedboard` but is not a Helion TAP.
        if std::env::var("HELION_OFL_BOARD").is_err() {
            assert_eq!(resolve_ofl_board(Some("xc7z020clg484-1")).as_deref(), Some("zedboard"));
            assert!(lookup_had_board("xc7z020clg484-1").is_none());
            // openFPGALoader --list-boards names (v1.x).
            for (part, board, tested) in [
                ("xc7a35t", "arty_a7_35t", false),
                ("xc7a35tcsg324-1", "arty_a7_35t", false),
                ("xc7a35tcpg236-1", "basys3", false),
                ("xc7a100tcsg324-1", "nexys_a7_100", false),
                ("xc7z020clg484-1", "zedboard", true),
                ("xc7z020", "zedboard", true),
            ] {
                assert_eq!(resolve_ofl_board(Some(part)).as_deref(), Some(board), "{part}");
                assert_eq!(x7_board_hardware_tested(part), tested, "{part}");
            }
            assert_eq!(resolve_ofl_board(Some("xc7z020clg400-1")), None, "PYNQ/Zybo package is not the ZedBoard");
        }
        assert_eq!(
            resolve_ofl_board(Some("HL10T-C32-1")).as_deref(),
            Some("helion_hl10t")
        );
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "none");
        }
        assert_eq!(resolve_ofl_board(Some("HL10T-C32-1")), None);
        unsafe {
            std::env::set_var("HELION_OFL_BOARD", "custom_board");
        }
        assert_eq!(
            resolve_ofl_board(Some("HL10T-C32-1")).as_deref(),
            Some("custom_board")
        );
        unsafe {
            std::env::remove_var("HELION_OFL_BOARD");
        }
        let table = had_board_id_table_text();
        assert!(table.contains("helion_hl10t"));
        assert!(table.contains("TAP_readback=none"));
        assert!(!table.to_ascii_lowercase().contains("done=1 from table"));
    }

    #[test]
    fn tap_ir_len_and_tick_reset_path() {
        assert_eq!(Tap::IR_LEN, 6);
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        assert_eq!(tap.state, TapState::TestLogicReset);
        for _ in 0..5 {
            let _ = tap.tick(true, false);
        }
        assert_eq!(tap.state, TapState::TestLogicReset);
        let _ = tap.tick(false, false);
        assert_eq!(tap.state, TapState::RunTestIdle);
        tap.reset();
        assert_eq!(tap.state, TapState::TestLogicReset);
        assert_eq!(tap.ir, IR_IDCODE);
        assert!(tap.cfg_last_err().is_none());
    }

    #[test]
    fn usr1_jtag_dr_scans_capture_bram_words() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        // Plant known words in fabric BRAM major 0 (capture RAM stand-in).
        tap.fabric_mut()
            .bram_write_word(0, 0, 0x0000_0000_0000_0001);
        tap.fabric_mut()
            .bram_write_word(0, 1, 0x0000_0000_0000_0002);
        tap.fabric_mut()
            .bram_write_word(0, 2, 0xABCD_EF01_2345_6789);
        tap.fabric_mut()
            .bram_write_word(0, 3, 0x1111_2222_3333_4444);

        let words = tap.usr1_upload_bram(0, 0, 4, 4);
        assert_eq!(words[0], 0x0000_0000_0000_0001);
        assert_eq!(words[1], 0x0000_0000_0000_0002);
        assert_eq!(words[2], 0xABCD_EF01_2345_6789);
        assert_eq!(words[3], 0x1111_2222_3333_4444);
        assert_eq!(tap.ir, IR_USR1);

        // Ring wrap: start mid-window, wrap to front.
        let wrapped = tap.usr1_upload_bram(0, 2, 4, 4);
        assert_eq!(wrapped, vec![words[2], words[3], words[0], words[1]]);
    }

    #[test]
    fn usr1_rle_upload_fewer_dr_scans_on_runs() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        // Gold-like q3 window as packed 1-bit sample words: 7×0, 7×1, 1×0 → 3 runs.
        let pattern = [0u64, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 0, 0xA5];
        for (i, &w) in pattern.iter().enumerate() {
            tap.fabric_mut().bram_write_word(0, i, w);
        }
        let raw = tap.usr1_upload_bram(0, 0, pattern.len(), pattern.len() as u32);
        assert_eq!(raw, pattern);

        let rle = tap.usr1_upload_bram_rle(0, 0, pattern.len(), pattern.len() as u32);
        assert_eq!(rle.words, pattern);
        assert_eq!(rle.raw_scans, pattern.len());
        assert!(
            rle.dr_scans < rle.raw_scans,
            "RLE must cut DR traffic: dr_scans={} raw={}",
            rle.dr_scans,
            rle.raw_scans
        );
        // 4 compact runs (7×0, 7×1, 1×0, 1×A5) + header → 5 data DRs vs 16 raw.
        assert_eq!(rle.n_tokens, 4);
        assert_eq!(rle.dr_scans, 5);
    }

    #[test]
    fn usr1_rle_roundtrip_escape_high_bits() {
        let words = vec![0xABCD_EF01_2345_6789u64; 5];
        let tok = rle_encode_words(&words);
        assert_eq!(tok.len(), 2, "escape + value");
        assert_eq!(rle_expand_tokens(&tok, 5), words);
    }

    #[test]
    fn usr1_tick_bitbang_matches_high_level_upload() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        tap.fabric_mut()
            .bram_write_word(1, 0, 0x55AA_55AA_55AA_55AA);
        tap.fabric_mut()
            .bram_write_word(1, 1, 0xF00D_F00D_F00D_F00D);

        // High-level set ptr
        tap.usr1_set_ptr(1, 0, 2);
        assert_eq!(tap.usr1_major, 1);
        assert_eq!(tap.usr1_addr, 0);
        assert_eq!(tap.usr1_wrap, 2);

        // Tick-accurate Shift-DR of one USR1 word (must already be in IR_USR1 / idle).
        // Walk: Select-DR → Capture-DR → Shift-DR ×64 → Exit1 → Update → Idle
        fn shift_dr_u64_tick(tap: &mut Tap, tdi_val: u64) -> u64 {
            tap.tick(true, false); // Select-DR
            tap.tick(false, false); // Capture-DR
            tap.tick(false, false); // Shift-DR
            assert_eq!(tap.state, TapState::ShiftDr);
            let mut scanned = 0u64;
            for i in 0..64 {
                let tdi = ((tdi_val >> i) & 1) != 0;
                let last = i == 63;
                let tdo = tap.tick(last, tdi);
                if tdo {
                    scanned |= 1u64 << i;
                }
            }
            assert_eq!(tap.state, TapState::Exit1Dr);
            tap.tick(true, false); // Update-DR
            tap.tick(false, false); // Idle
            scanned
        }

        let w0 = shift_dr_u64_tick(&mut tap, 0);
        assert_eq!(
            w0, 0x55AA_55AA_55AA_55AA,
            "Capture-DR must load BRAM via IR_USR1"
        );
        assert_eq!(tap.usr1_addr, 1, "Update-DR auto-inc");
        let w1 = shift_dr_u64_tick(&mut tap, 0);
        assert_eq!(w1, 0xF00D_F00D_F00D_F00D);
        assert_eq!(tap.usr1_addr, 0, "wrap back to 0");
    }

    #[test]
    fn parse_scan_usb_dedups_and_skips_header_chatter() {
        let raw = concat!(
            "empty\n",
            "No USB devices found\n",
            "Bus device vid:pid       probe type      manufacturer serial               product\n",
            "FTDI 0x0403:0x6010 probe type FTDI\n",
            "FTDI 0x0403:0x6010 probe type FTDI\n",
            "noise without hex id probe\n",
        );
        let probes = parse_scan_usb_output(raw);
        assert_eq!(probes.len(), 1, "{probes:?}");
        assert!(probes[0].detail.contains("0x0403"));
        assert_eq!(probes[0].source, UsbProbeSource::OpenFpgaLoader);
        assert!(parse_scan_usb_output("Usage: openFPGALoader [options]\n").is_empty());
    }

    fn bitgen_structural_counter() -> (Device, Bitstream) {
        use helion_bits::bitgen;
        use helion_ir::Design;
        use helion_pack::pack;
        use helion_place::place;
        use helion_route::route;
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let packed = pack(&Design::structural_counter(), &dev).unwrap();
        let placed = place(&packed, &dev).unwrap();
        let routed = route(&placed, &dev).unwrap();
        let bits = bitgen(&dev, &routed).unwrap();
        (dev, bits)
    }

    #[test]
    fn overlay_counter_blink_led_gold_not_board_done() {
        let (dev, bits) = bitgen_structural_counter();
        refuse_empty_bitstream(&bits).expect("counter bitstream must have frames");
        assert!(!bitstream_is_empty(&bits));
        let r = overlay_program_led(&dev, &bits, 16).expect("overlay");
        assert_eq!(r.led, COUNTER_OVERLAY_LED, "gold counter LED overlay {r:?}");
        // Waveform proof: LED changes across cycles (not all-0 / all-1).
        assert!(
            r.led.contains('0') && r.led.contains('1'),
            "blink waveform must include 0 and 1: {}",
            r.led
        );
        assert_ne!(r.led, "0".repeat(r.led.len()), "LED must not be all-0");
        assert_ne!(r.led, "1".repeat(r.led.len()), "LED must not be all-1");
        let line = r.summary_line();
        assert!(line.contains("overlay"), "{line}");
        assert!(
            line.contains(&format!("LED={COUNTER_OVERLAY_LED}")),
            "{line}"
        );
        assert!(line.contains("not board DONE"), "{line}");
        assert!(line.contains("sim_INIT="), "{line}");
        assert!(line.contains("sim_DONE="), "{line}");
        assert!(line.contains("sim_GWE="), "{line}");
        // Bare DONE= (board-style) must not appear; only sim_DONE=.
        assert!(!line.contains(" DONE="), "{line}");
        assert!(
            !line.to_ascii_lowercase().contains("board done=1"),
            "{line}"
        );
        // Sim fabric STAT after a real bitstream is not a board/native TDO claim.
        assert!(r.stat.done && r.stat.gwe);
    }

    #[test]
    fn ofl_refuses_empty_frame_hbits_before_spawn_no_done() {
        // Strongest proof: no fake OFL on PATH — empty-frame HBIT still Err before spawn.
        let _guard = OFL_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("helion-ofl-empty-frames");
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("missing-openFPGALoader-must-not-matter");
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let bits_path = dir.join("empty-frames.hbits");
        std::fs::write(&bits_path, &Bitstream::empty(&dev).packets).unwrap();
        unsafe {
            std::env::set_var("HELION_OPENFPGALOADER", &missing);
        }
        unsafe {
            std::env::remove_var("HELION_OFL_DRY_RUN");
        }
        let cable = resolve_cable("ofl").unwrap();
        assert_eq!(cable.backend, CableBackend::OpenFpgaLoader);
        let err = program_hbits_with_cable(&dev, &bits_path, &cable, false).unwrap_err();
        assert!(
            err.contains(ERR_CODE_EMPTY_BITSTREAM),
            "stable empty code missing: {err}"
        );
        assert!(
            err.contains("empty bitstream refused") || err.contains("refusing DONE on empty"),
            "empty-frame HBIT must refuse before OFL spawn: {err}"
        );
        assert!(!err.contains("DONE=1"), "{err}");
        // Missing binary must not be the failure mode — gate is pre-spawn.
        assert!(
            !err.contains("not a file") && !err.contains("No such file"),
            "must refuse before spawn/missing binary: {err}"
        );
        unsafe {
            std::env::remove_var("HELION_OPENFPGALOADER");
        }
    }

    #[test]
    fn overlay_and_lab_gate_refuse_empty_bitstream_never_done() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let empty = Bitstream::empty(&dev);
        let err = refuse_empty_bitstream(&empty).unwrap_err();
        assert!(
            err.contains(ERR_CODE_EMPTY_BITSTREAM),
            "stable empty code missing: {err}"
        );
        assert!(
            err.to_ascii_lowercase().contains("empty")
                || err.to_ascii_lowercase().contains("refus"),
            "{err}"
        );
        assert!(!err.contains("DONE=1"), "{err}");
        let ov = overlay_program_led(&dev, &empty, 16).unwrap_err();
        assert!(
            ov.contains(ERR_CODE_EMPTY_BITSTREAM),
            "stable empty code missing: {ov}"
        );
        assert!(
            ov.to_ascii_lowercase().contains("empty") || ov.to_ascii_lowercase().contains("refus"),
            "{ov}"
        );
        assert!(!ov.contains("DONE=1"), "{ov}");
        assert!(!ov.to_ascii_lowercase().contains("board done"), "{ov}");
    }

    #[test]
    fn native_and_ofl_done_only_from_live_stat_never_invent_tdo() {
        // Native: no device / feature-off → Err, never Ok(STAT) / invented TDO.
        // Non-empty so empty-gate does not fire before open_probe / NotImplemented.
        let dir = std::env::temp_dir().join("helion-native-ofl-live-stat-honesty");
        let _ = std::fs::create_dir_all(&dir);
        let nonzero = dir.join("nonzero.bin");
        std::fs::write(&nonzero, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let native_err = try_native_mpsse_program_stat(&nonzero, false).unwrap_err();
        if cfg!(feature = "usb-native") {
            assert!(
                matches!(native_err, NativeUsbError::Io(_)),
                "{native_err:?}"
            );
        } else {
            assert!(
                matches!(native_err, NativeUsbError::NotImplemented(_)),
                "{native_err:?}"
            );
        }
        let msg = native_err.to_string().to_ascii_lowercase();
        assert!(!msg.contains("done=1"), "{msg}");
        assert!(!msg.contains("tdo=0x"), "{msg}");

        // OFL parser never returns a Helion STAT word; SRAM Done ≠ TAP DONE.
        let (v, detail) = parse_ofl_verify_output("Done\n", "", OflReadbackKind::None, true);
        assert_eq!(v, None, "{detail}");
        assert!(detail.contains("TAP_readback=none"), "{detail}");
        assert!(!detail.to_ascii_lowercase().contains("stat=0x"), "{detail}");
        assert!(!detail.contains("DONE=1"), "{detail}");

        let ofl = OflProgramReport {
            command: "openFPGALoader -m t.hbits".into(),
            dry_run: false,
            exit_code: Some(0),
            stdout: "Done\n".into(),
            stderr: String::new(),
            board: Some("helion_hl10t".into()),
            tap_readback: false,
            readback: OflReadbackKind::None,
            verify_ok: None,
            verify_detail: "TAP_readback=none STAT=(no readback)".into(),
        };
        let line = ProgramOutcome::OpenFpgaLoader {
            bits: None,
            ofl,
            bytes: 0,
        }
        .summary_line("program", "HL10T-C32-1");
        assert!(line.contains("TAP_readback=none"), "{line}");
        assert!(line.contains("DONE=(no TAP STAT)"), "{line}");
        assert!(!line.contains("DONE=1"), "{line}");
        assert!(!line.to_ascii_lowercase().contains("stat=0x"), "{line}");
    }

    #[test]
    fn xvc_getinfo_settck_shift_and_tcp_bitstream_program() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let tap = Tap::new(&dev);
        let expected_idcode = tap.fabric().idcode;

        // 1. In-process XVC protocol verification
        let mut client = XvcClient::from_server(XvcServer::new(tap.clone()));
        let info = client.get_info().unwrap();
        assert_eq!(info.version, XVC_VERSION);
        assert_eq!(info.max_vector_len, XVC_DEFAULT_MAX_VECTOR_LEN);
        let applied_tck = client.set_tck(40).unwrap();
        assert_eq!(applied_tck, 40);
        assert_eq!(client.read_idcode().unwrap(), expected_idcode);

        // 2. TCP loopback XVC 1.0 server + client full bitstream programming
        let (addr, srv_handle) = spawn_xvc_tcp_server(tap, "127.0.0.1:0").unwrap();
        let mut tcp_client = XvcClient::connect(addr).unwrap();
        assert_eq!(tcp_client.set_tck(25).unwrap(), 25);
        assert_eq!(tcp_client.read_idcode().unwrap(), expected_idcode);

        let bits = Bitstream::empty(&dev);
        let stat = tcp_client.program_bitstream(&bits).unwrap();
        assert!(stat.done, "XVC TCP programming must set DONE=1");
        assert!(!stat.crc_err);
        drop(tcp_client);
        let final_srv = srv_handle.shutdown();
        assert!(final_srv.shift_ops > 5);
        assert!(final_srv.tap().fabric().stat.done);
    }

    #[test]
    fn cfgmem_mcs_intel_hex_and_multiboot_wbstar_fallback_recovery() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let golden_bits = Bitstream::empty(&dev);
        let update_bits = Bitstream::empty(&dev);

        let mb_cfg = MultiBootConfig {
            golden_addr: 0x0000_0100,
            wbstar_addr: 0x0001_0200, // Crosses 64 KiB boundary to exercise Intel HEX 04 ELA records
            watchdog_timer: 0x0000_4000,
            bus_width: CfgBusWidth::QspiX4,
        };

        let flash_img = build_multiboot_flash_image(&mb_cfg, &golden_bits, &update_bits).unwrap();
        let mcs = write_cfgmem_mcs(&flash_img, 0, CfgBusWidth::QspiX4);
        assert!(mcs.contains(":020000040000FA"), "MCS must contain ELA 0x0000 record");
        assert!(mcs.contains(":020000040001F9"), "MCS must contain ELA 0x0001 record across 64KB");
        assert!(mcs.ends_with(":00000001FF\n"), "MCS must end with EOF record");

        let parsed_img = parse_cfgmem_mcs(&mcs, CfgBusWidth::QspiX4).unwrap();
        assert_eq!(parsed_img, flash_img);

        // Corrupted checksum in MCS must be rejected
        let bad_mcs = mcs.replacen(":020000040000FA", ":020000040000FB", 1);
        assert!(parse_cfgmem_mcs(&bad_mcs, CfgBusWidth::QspiX4).is_err());

        // 1. Intact update image boots from WBSTAR
        let mut fab1 = Fabric::new(&dev);
        let rep_ok = simulate_multiboot_load(&mut fab1, &parsed_img, CfgBusWidth::QspiX4).unwrap();
        assert!(rep_ok.booted_update_image);
        assert!(!rep_ok.fallback_triggered);
        assert_eq!(rep_ok.active_boot_addr, mb_cfg.wbstar_addr);
        assert!(rep_ok.stat.done);

        // 2. Corrupted update image at WBSTAR triggers CRC error and falls back to Golden image
        let mut corrupted_img = parsed_img.clone();
        corrupted_img[mb_cfg.wbstar_addr as usize + 8] ^= 0xFF;
        let mut fab2 = Fabric::new(&dev);
        let rep_fb =
            simulate_multiboot_load(&mut fab2, &corrupted_img, CfgBusWidth::QspiX4).unwrap();
        assert!(!rep_fb.booted_update_image);
        assert!(rep_fb.fallback_triggered);
        assert!(rep_fb.crc_error_detected);
        assert_eq!(rep_fb.active_boot_addr, mb_cfg.golden_addr);
        assert!(rep_fb.stat.done);

        // 3. Erased update region (0xFF) triggers watchdog timeout and falls back to Golden image
        let mut erased_update = parsed_img;
        for b in &mut erased_update[mb_cfg.wbstar_addr as usize..] {
            *b = 0xFF;
        }
        let mut fab3 = Fabric::new(&dev);
        let rep_wdt =
            simulate_multiboot_load(&mut fab3, &erased_update, CfgBusWidth::QspiX4).unwrap();
        assert!(rep_wdt.fallback_triggered);
        assert!(rep_wdt.watchdog_timeout_detected);
        assert_eq!(rep_wdt.active_boot_addr, mb_cfg.golden_addr);
        assert!(rep_wdt.stat.done);
    }

    #[test]
    fn jtag_spi_flash_erase_program_verify_and_boot() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let mut tap = Tap::new(&dev);
        let flash = SpiFlashSim::new(2 * SPI_SECTOR_SIZE);
        let mut bridge = JtagSpiBridge::new(&mut tap, flash);

        assert_eq!(bridge.read_jedec_id().unwrap(), DEFAULT_JEDEC_ID);

        // Page program without WREN (0x06) must be rejected by flash state machine
        assert!(bridge.flash.transfer(&[SPI_CMD_PP, 0, 0, 0, 0xAA]).is_err());

        let bits = Bitstream::empty(&dev);
        let img = write_cfgmem_bin(&bits, CfgBusWidth::SpiX1);

        let report = bridge.erase_program_verify(0x0000_0100, &img, true).unwrap();
        assert!(report.verified);
        assert_eq!(report.jedec_id, DEFAULT_JEDEC_ID);
        assert_eq!(report.bytes_programmed, img.len());
        assert!(report.sectors_erased >= 1);
        assert!(report.pages_programmed >= 1);
        assert!(report.jtag_dr_scans > 0);
        assert_eq!(report.expected_crc32, report.readback_crc32);
        assert_eq!(report.expected_sha256, report.readback_sha256);

        let boot_stat = bridge.boot_fabric_from_flash(0x0000_0100, img.len()).unwrap();
        assert!(boot_stat.done);
    }

    #[test]
    fn bitstream_crypto_aes256_hmac_key_rolling_and_tamper_rejection() {
        let dev = Device::load_part("HL10T-C32-1").unwrap();
        let bits = Bitstream::empty(&dev);

        let efuse_key = [0x42u8; 32];
        let bbram_key = [0x99u8; 32];
        let hmac_key = [0xA5u8; 32];
        let iv = [0x11u8; 12];

        let auth_img = encrypt_and_sign_bitstream(
            &bits,
            KeySource::Efuse,
            &efuse_key,
            &hmac_key,
            iv,
            64, // Force multi-segment key rolling
        );

        let keystore = DeviceKeyStore::new(hmac_key)
            .with_efuse_key(efuse_key)
            .with_bbram_key(bbram_key)
            .with_force_efuse_key(true);

        // 1. Authentic bitstream verifies, rolls keys across segments, and programs TAP to DONE=1
        let mut tap = Tap::new(&dev);
        let (cstat, hw_res) = program_authenticated_bitstream(&mut tap, &auth_img, &keystore);
        assert!(hw_res.is_ok());
        assert!(cstat.done);
        assert!(!cstat.has_tamper());
        assert!(cstat.keys_rolled >= 2, "Expected multi-segment key rolling");
        assert_eq!(cstat.key_source_active, Some(KeySource::Efuse));

        // 2. 1-bit tamper in ciphertext/body -> rejected by SHA-256 HMAC before touching fabric
        let mut tampered_body = auth_img.clone();
        tampered_body[36] ^= 0x01;
        let mut tap_tamper = Tap::new(&dev);
        let (tstat, tres) =
            program_authenticated_bitstream(&mut tap_tamper, &tampered_body, &keystore);
        assert!(tres.is_err());
        assert!(tstat.hmac_error);
        assert!(tstat.sec_violation);
        assert!(!tstat.done);
        assert!(!tap_tamper.fabric().stat.done);

        // 3. Wrong key source when force_efuse_key is set -> rejected with key_source_mismatch
        let bbram_img =
            encrypt_and_sign_bitstream(&bits, KeySource::Bbram, &bbram_key, &hmac_key, iv, 64);
        let mut tap_ks = Tap::new(&dev);
        let (kstat, kres) = program_authenticated_bitstream(&mut tap_ks, &bbram_img, &keystore);
        assert!(kres.is_err());
        assert!(kstat.key_source_mismatch);
        assert!(kstat.sec_violation);
        assert!(!kstat.done);
    }
}
