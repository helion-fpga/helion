//! Native FTDI **MPSSE opcode** path for Helion TAP (CFG_W / STAT).
//!
//! Builds FTDI MPSSE command streams (AN_108-class opcodes) for IEEE 1149.1
//! IR/DR shifts used by Helion `IR_CFG_W` / `IR_STAT`. With feature
//! `usb-native`, [`NativeFtdiMpsse`] opens a real FTDI (VID 0x0403) via rusb
//! **once** into a persistent session handle and drives MPSSE bulk OUT/IN
//! without reopen thrash on each CFG_W / STAT. Without a device it returns an
//! honest [`crate::NativeUsbError::Io`] — **never** invents Helion TAP STAT.
//!
//! Without `usb-native` (or when rusb is unavailable at build time), open /
//! program / read_stat return [`crate::NativeUsbError::NotImplemented`] so
//! callers fall back to openFPGALoader — same honesty contract as the old
//! [`crate::NativeFtdiStub`].
//!
//! This module must **never** claim board DONE without a successful STAT
//! readback from a real probe. Opcode builders + session lifecycle are
//! unit-tested without hardware.

use std::path::Path;

use helion_bits::Bitstream;

#[cfg(feature = "usb-native")]
use crate::ERR_CODE_USB_0;
use crate::native_usb::enumerate_ftdi;
#[cfg(feature = "usb-native")]
use crate::native_usb::{FTDI_PID_FT2232H, FTDI_VID};
/// Build an MPSSE opcode builder (`MpsseOpcodeBuilder`) + JTAG engine drivers.
use crate::jtag_engine::{ChainDevice, JtagEngine, MpssePort};
use crate::mpsse::{self, MpsseCmd};
use crate::{
    ERR_CODE_EMPTY_BITSTREAM, HadUsbTransport, IR_CFG_W, IR_IDCODE, IR_STAT, NativeUsbError,
};

// --- Xilinx 7-series UG470 JTAG configuration constants -------------------------

pub const X7_IR_BYPASS: u8 = 0x3F;
pub const X7_IR_CFG_OUT: u8 = 0x04;
pub const X7_IR_CFG_IN: u8 = 0x05;
pub const X7_IR_IDCODE: u8 = 0x09;
pub const X7_IR_JPROGRAM: u8 = 0x0B;
pub const X7_IR_JSTART: u8 = 0x0C;
pub const X7_IR_JSHUTDOWN: u8 = 0x0D;
pub const ARM_DAP_IR_LEN: u8 = 4;
pub const ARM_DAP_IR_BYPASS: u8 = 0x0F;

pub const X7_STAT_CRC_ERR: u32 = 1 << 0;
pub const X7_STAT_EOS: u32 = 1 << 4;
pub const X7_STAT_GTS_CFG_B: u32 = 1 << 8;
pub const X7_STAT_GWE: u32 = 1 << 9;
pub const X7_STAT_INIT_COMPLETE: u32 = 1 << 12;
pub const X7_STAT_INIT_B: u32 = 1 << 13;
pub const X7_STAT_DONE: u32 = 1 << 14;
pub const X7_STAT_ID_ERR: u32 = 1 << 15;

// --- FTDI MPSSE opcodes (subset used for JTAG) --------------------------------
// Bit flags (FTDI AN_108 / libftdi / OpenOCD):
//   WRITE_NEG=0x01  BITMODE=0x02  READ_NEG=0x04  LSB=0x08
//   DO_WRITE=0x10   DO_READ=0x20  WRITE_TMS=0x40

/// Clock Data Bytes Out on -ve clock edge LSB first (TDI, TMS held).
pub const MPSSE_CLK_BYTES_OUT_NEG_LSB: u8 = 0x19; // WRITE_NEG|LSB|DO_WRITE
/// Clock Data Bytes In on +ve / Out on -ve LSB first.
pub const MPSSE_CLK_BYTES_INOUT_LSB: u8 = 0x39; // WRITE_NEG|LSB|DO_WRITE|DO_READ
/// Clock Data Bits Out on -ve LSB first (TDI bits, length = nbits-1).
pub const MPSSE_CLK_BITS_OUT_NEG_LSB: u8 = 0x1B;
/// Clock Data Bits In/Out LSB first.
pub const MPSSE_CLK_BITS_INOUT_LSB: u8 = 0x3B;
/// Clock TMS Bits Out on -ve LSB first (bit7 of data = TDI held).
pub const MPSSE_CLK_TMS_OUT_NEG_LSB: u8 = 0x4B;
/// Clock TMS Bits Out on -ve + In on +ve LSB first.
pub const MPSSE_CLK_TMS_INOUT_LSB: u8 = 0x6B;
/// Set data bits low byte (value, direction). ADBUS0..7.
pub const MPSSE_SET_DATA_LOW: u8 = 0x80;
/// Read data bits low byte.
pub const MPSSE_GET_DATA_LOW: u8 = 0x81;
/// Set TCK/SK divisor (lo, hi) — actual freq = 60MHz / (1+div) on HS.
pub const MPSSE_SET_CLK_DIVISOR: u8 = 0x86;
/// Send immediate (flush to USB).
pub const MPSSE_SEND_IMMEDIATE: u8 = 0x87;
/// Disable divide-by-5 (FT2232H high-speed).
pub const MPSSE_DISABLE_DIV5: u8 = 0x8A;

/// Default ADBUS direction for JTAG: SK/TCK=out, DO/TDI=out, DI/TDO=in, TMS=out.
/// Bits: 0=TCK, 1=TDI, 2=TDO, 3=TMS → direction 0b0000_1011 = 0x0B.
pub const JTAG_DIR_LOW: u8 = 0x0B;
/// Idle levels: TCK=0, TDI=0, TMS=1 (typical idle before shift).
pub const JTAG_VAL_IDLE: u8 = 0x08; // TMS high

/// FTDI vendor control: set bitmode (value = mask | (mode<<8)).
#[allow(dead_code)]
const SIO_SET_BITMODE_REQUEST: u8 = 0x0B;
#[allow(dead_code)]
const SIO_RESET_REQUEST: u8 = 0x00;
#[allow(dead_code)]
const BITMODE_MPSSE: u8 = 0x02;
#[allow(dead_code)]
const BITMODE_RESET: u8 = 0x00;

/// Builder for FTDI MPSSE command byte streams (no USB I/O).
#[derive(Clone, Debug, Default)]
pub struct MpsseOpcodeBuilder {
    buf: Vec<u8>,
}

impl MpsseOpcodeBuilder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Disable /5 and set clock divisor (smaller → faster).
    pub fn init_clock(&mut self, divisor: u16) -> &mut Self {
        self.buf.push(MPSSE_DISABLE_DIV5);
        self.buf.push(MPSSE_SET_CLK_DIVISOR);
        self.buf.push((divisor & 0xff) as u8);
        self.buf.push((divisor >> 8) as u8);
        self
    }

    /// Set ADBUS value/direction (JTAG pins).
    pub fn set_low_byte(&mut self, value: u8, direction: u8) -> &mut Self {
        self.buf.push(MPSSE_SET_DATA_LOW);
        self.buf.push(value);
        self.buf.push(direction);
        self
    }

    pub fn send_immediate(&mut self) -> &mut Self {
        self.buf.push(MPSSE_SEND_IMMEDIATE);
        self
    }

    /// Shift `nbits` (1..=7) TMS bits LSB-first; hold TDI at `tdi` for the burst.
    pub fn tms_out(&mut self, tms_bits: u8, nbits: u8, tdi: bool) -> &mut Self {
        assert!((1..=7).contains(&nbits), "TMS burst 1..=7 bits");
        self.buf.push(MPSSE_CLK_TMS_OUT_NEG_LSB);
        self.buf.push(nbits - 1);
        let mut b = tms_bits & ((1u8 << nbits) - 1);
        if tdi {
            b |= 0x80;
        }
        self.buf.push(b);
        self
    }

    /// TMS burst with TDO capture (returns `ceil(nbits/8)` read bytes later).
    pub fn tms_inout(&mut self, tms_bits: u8, nbits: u8, tdi: bool) -> &mut Self {
        assert!((1..=7).contains(&nbits));
        self.buf.push(MPSSE_CLK_TMS_INOUT_LSB);
        self.buf.push(nbits - 1);
        let mut b = tms_bits & ((1u8 << nbits) - 1);
        if tdi {
            b |= 0x80;
        }
        self.buf.push(b);
        self
    }

    /// Shift whole bytes on TDI (TMS held by pin state — caller keeps TMS=0 in Shift-*).
    pub fn tdi_bytes_out(&mut self, data: &[u8]) -> &mut Self {
        if data.is_empty() {
            return self;
        }
        let n = data.len() - 1; // MPSSE length is count-1
        self.buf.push(MPSSE_CLK_BYTES_OUT_NEG_LSB);
        self.buf.push((n & 0xff) as u8);
        self.buf.push(((n >> 8) & 0xff) as u8);
        self.buf.extend_from_slice(data);
        self
    }

    /// Shift whole bytes TDI with TDO capture.
    pub fn tdi_bytes_inout(&mut self, data: &[u8]) -> &mut Self {
        if data.is_empty() {
            return self;
        }
        let n = data.len() - 1;
        self.buf.push(MPSSE_CLK_BYTES_INOUT_LSB);
        self.buf.push((n & 0xff) as u8);
        self.buf.push(((n >> 8) & 0xff) as u8);
        self.buf.extend_from_slice(data);
        self
    }

    /// Shift 1..=8 TDI bits (length = nbits-1).
    pub fn tdi_bits_out(&mut self, bits: u8, nbits: u8) -> &mut Self {
        assert!((1..=8).contains(&nbits));
        self.buf.push(MPSSE_CLK_BITS_OUT_NEG_LSB);
        self.buf.push(nbits - 1);
        self.buf.push(bits);
        self
    }

    pub fn tdi_bits_inout(&mut self, bits: u8, nbits: u8) -> &mut Self {
        assert!((1..=8).contains(&nbits));
        self.buf.push(MPSSE_CLK_BITS_INOUT_LSB);
        self.buf.push(nbits - 1);
        self.buf.push(bits);
        self
    }

    /// 5× TMS=1 → Test-Logic-Reset, then TMS=0 → Run-Test/Idle.
    pub fn jtag_reset_to_idle(&mut self) -> &mut Self {
        self.set_low_byte(JTAG_VAL_IDLE, JTAG_DIR_LOW);
        // 5 bits TMS=1
        self.tms_out(0x1f, 5, false);
        // TMS=0 → Idle
        self.tms_out(0x00, 1, false);
        self
    }

    /// From Idle: enter Shift-IR (TMS: 1,1,0,0).
    pub fn jtag_enter_shift_ir(&mut self) -> &mut Self {
        // Select-DR, Select-IR, Capture-IR, Shift-IR
        self.tms_out(0x03, 4, false); // 1100 LSB-first = bits 0,1 =1,1 then 0,0 → wait
        // LSB-first: bit0 first. Want TMS sequence 1,1,0,0 → bits = 0b0011
        self
    }

    /// From Idle: enter Shift-DR (TMS: 1,0,0).
    pub fn jtag_enter_shift_dr(&mut self) -> &mut Self {
        // TMS 1,0,0 → 0b001 LSB-first
        self.tms_out(0x01, 3, false);
        self
    }

    /// Exit Shift-* with last data bit already issued via TMS=1 on last bit,
    /// then Update (TMS=1) → Idle (TMS=0). Prefer [`Self::jtag_exit_shift_update_idle`].
    pub fn jtag_exit_shift_update_idle(&mut self) -> &mut Self {
        // Currently in Exit1-*: TMS=1 → Update, TMS=0 → Idle
        self.tms_out(0x01, 2, false); // 1,0
        self
    }

    /// Encode a full Helion 6-bit IR shift (LSB first) from Run-Test/Idle.
    ///
    /// Last IR bit is presented with TMS=1 (→ Exit1-IR); then Update→Idle.
    /// Returns expected TDO capture byte count when using inout variants (0 here —
    /// this helper uses out-only TMS/TDI for bring-up encode tests).
    pub fn helion_shift_ir(&mut self, ir: u8) -> &mut Self {
        // Idle → Shift-IR: TMS 1,1,0,0
        self.tms_out(0x03, 4, false);
        // Shift 5 LSBs with TMS=0, then last bit with TMS=1 via TMS command
        // Bits 0..4: TDI data bits via bit shifts with TMS held 0.
        // Use TMS bursts that also carry TDI in bit7 for the final bit.
        let low5 = ir & 0x1f;
        // Clock 5 TDI bits (nbits=5) while TMS=0 — use bit out, then fix pin TMS=0.
        self.set_low_byte(0x00, JTAG_DIR_LOW); // TMS=0 for shift
        self.tdi_bits_out(low5, 5);
        // Last bit (bit5) with TMS=1 → Exit1-IR; TDI = ir bit5
        let tdi_last = ((ir >> 5) & 1) != 0;
        self.tms_out(0x01, 1, tdi_last);
        // Update-IR (TMS=1) → Idle (TMS=0)
        self.tms_out(0x01, 2, false);
        self
    }

    /// Encode a 32-bit DR shift from Idle (out-only; for CFG_W use byte path).
    pub fn helion_shift_dr_u32(&mut self, val: u32) -> &mut Self {
        self.tms_out(0x01, 3, false); // → Shift-DR
        self.set_low_byte(0x00, JTAG_DIR_LOW); // TMS=0
        let bytes = val.to_le_bytes();
        // 31 bits as bytes+bits, last bit with TMS=1
        self.tdi_bytes_out(&bytes[..3]); // 24 bits
        self.tdi_bits_out(bytes[3] & 0x7f, 7); // bits 24..30
        let tdi_last = (bytes[3] & 0x80) != 0;
        self.tms_out(0x01, 1, tdi_last); // bit 31 + Exit1-DR
        self.tms_out(0x01, 2, false); // Update → Idle
        self
    }

    /// Encode a 32-bit DR shift with TDO capture (INOUT opcodes).
    ///
    /// Layout matches [`parse_stat_tdo_mpsse`]: 3 byte-INOUT + 7-bit INOUT +
    /// 1-bit TMS-INOUT → [`STAT_CAPTURE_TDO_LEN`] USB read bytes. Out-only
    /// Update→Idle follows (no extra TDO).
    pub fn helion_shift_dr_u32_capture(&mut self, val: u32) -> &mut Self {
        self.tms_out(0x01, 3, false); // → Shift-DR
        self.set_low_byte(0x00, JTAG_DIR_LOW); // TMS=0
        let bytes = val.to_le_bytes();
        self.tdi_bytes_inout(&bytes[..3]); // 24 bits → 3 TDO bytes
        self.tdi_bits_inout(bytes[3] & 0x7f, 7); // bits 24..30 → 1 TDO byte
        let tdi_last = (bytes[3] & 0x80) != 0;
        self.tms_inout(0x01, 1, tdi_last); // bit 31 + Exit1-DR → 1 TDO byte
        self.tms_out(0x01, 2, false); // Update → Idle (out-only)
        self
    }

    /// Encode Helion `IR_STAT` then 32-bit DR scan **with TDO capture**.
    pub fn helion_read_stat(&mut self) -> &mut Self {
        self.helion_shift_ir(IR_STAT);
        self.helion_shift_dr_u32_capture(0)
    }

    /// Out-only STAT request (no TDO expected) — for encode/smoke without capture.
    pub fn helion_read_stat_out_only(&mut self) -> &mut Self {
        self.helion_shift_ir(IR_STAT);
        self.helion_shift_dr_u32(0)
    }

    /// Encode Helion `IR_IDCODE` then 32-bit DR scan.
    pub fn helion_read_idcode(&mut self) -> &mut Self {
        self.helion_shift_ir(IR_IDCODE);
        self.helion_shift_dr_u32(0)
    }

    /// Encode Helion `IR_CFG_W` then shift full `.hbits` packet bytes as DR.
    ///
    /// Last payload bit uses TMS=1; Update-DR commits on a real TAP. This only
    /// builds opcodes — no STAT is invented here.
    pub fn helion_cfg_w_packets(&mut self, packets: &[u8]) -> &mut Self {
        self.helion_shift_ir(IR_CFG_W);
        if packets.is_empty() {
            return self;
        }
        self.tms_out(0x01, 3, false); // → Shift-DR
        self.set_low_byte(0x00, JTAG_DIR_LOW);
        let nbits = packets.len() * 8;
        // All but last bit via bytes/bits; last bit via TMS=1 command.
        if nbits == 1 {
            let tdi = (packets[0] & 1) != 0;
            self.tms_out(0x01, 1, tdi);
        } else {
            let full_bytes = (nbits - 1) / 8;
            let rem = (nbits - 1) % 8;
            if full_bytes > 0 {
                self.tdi_bytes_out(&packets[..full_bytes]);
            }
            if rem > 0 {
                let b = packets[full_bytes];
                self.tdi_bits_out(b & ((1u8 << rem) - 1), rem as u8);
            }
            let last_idx = nbits - 1;
            let tdi_last = ((packets[last_idx / 8] >> (last_idx % 8)) & 1) != 0;
            self.tms_out(0x01, 1, tdi_last);
        }
        self.tms_out(0x01, 2, false); // Update-DR → Idle
        self
    }
}

/// Expected bulk-IN byte count for [`MpsseOpcodeBuilder::helion_shift_dr_u32_capture`].
pub const STAT_CAPTURE_TDO_LEN: usize = 5; // 3 bytes + 7-bit + 1-bit TMS

/// Pack a Helion STAT word into the MPSSE TDO response layout (mock / unit tests).
///
/// Mirrors FTDI bit-mode packing: an n-bit read is left-aligned in its byte
/// (first TDO bit at bit 8-n). Byte clocks are LSB-first LE bytes.
pub fn pack_mock_stat_tdo(word: u32) -> [u8; STAT_CAPTURE_TDO_LEN] {
    let le = word.to_le_bytes();
    let mut out = [0u8; STAT_CAPTURE_TDO_LEN];
    out[0] = le[0];
    out[1] = le[1];
    out[2] = le[2];
    // bits 24..30 → one response byte, left-aligned: an n-bit LSB-first
    // read shifts in at bit 7, so the first bit lands at bit 8-n = 1.
    out[3] = (((word >> 24) & 0x7f) as u8) << 1;
    // bit 31 → TMS-INOUT response, first (only) bit in bit7
    out[4] = if (word >> 31) & 1 != 0 { 0x80 } else { 0x00 };
    out
}

/// Parse Helion STAT `u32` from MPSSE bulk-IN bytes produced by a capture DR.
///
/// Returns `Err` on short/empty buffers — **never** invents STARTUP_WORD / DONE.
pub fn parse_stat_tdo_mpsse(tdo: &[u8]) -> Result<u32, String> {
    if tdo.len() < STAT_CAPTURE_TDO_LEN {
        return Err(format!(
            "STAT TDO short: got {} byte(s), need {STAT_CAPTURE_TDO_LEN} (refusing invented STAT)",
            tdo.len()
        ));
    }
    let b0 = tdo[0];
    let b1 = tdo[1];
    let b2 = tdo[2];
    let mut word = u32::from(b0) | (u32::from(b1) << 8) | (u32::from(b2) << 16);
    // 7-bit response, left-aligned: bit1 = TDO bit24 … bit7 = TDO bit30
    // (OpenOCD mpsse.c `buffer_add_read(…, 8 - this_bits)`).
    word |= u32::from(tdo[3] >> 1) << 24;
    // 1-bit TMS response: bit7 = TDO bit31
    if (tdo[4] >> 7) & 1 != 0 {
        word |= 1u32 << 31;
    }
    Ok(word)
}

/// Refuse to send Helion configuration opcodes unless the TAP read back
/// (`tdo` from [`NativeFtdiMpsse::encode_read_idcode`]) is the bitstream's
/// part. A ZedBoard on the cable reads 0x03727093 or the ARM DAP, and gets
/// nothing.
pub fn check_tap_idcode(tdo: &[u8], want: u32) -> Result<u32, NativeUsbError> {
    let got = parse_stat_tdo_mpsse(tdo).map_err(|e| NativeUsbError::Io(format!("native MPSSE: IDCODE read failed: {e}")))?;
    if got != want {
        let part = crate::HAD_KNOWN_BOARDS.iter().find(|b| b.idcode == want).map_or("this bitstream's part", |b| b.part);
        return Err(NativeUsbError::Io(format!(
            "native MPSSE: TAP IDCODE {got:#010x} is not {part} ({want:#010x}); refusing to send Helion configuration to another device"
        )));
    }
    Ok(got)
}

/// True when Helion STAT bit5 (DONE) is set — does not invent the word.
pub fn stat_word_done(word: u32) -> bool {
    (word >> helion_fabric::Stat::BIT_DONE) & 1 != 0
}

/// Persistent FTDI MPSSE USB session: one open, many CFG_W/STAT xfers.
///
/// Holding the [`rusb::DeviceHandle`] avoids reopen thrash (claim/bitmode on
/// every bulk transfer). Drop closes the handle.
#[cfg(feature = "usb-native")]
struct FtdiMpsseSession {
    handle: rusb::DeviceHandle<rusb::GlobalContext>,
    bus: u8,
    address: u8,
    _iface: u8,
    /// Successful bulk xfers on this handle (OUT or INOUT).
    xfer_count: u32,
}

/// Native FTDI MPSSE transport (real USB when `usb-native` + device present).
///
/// When open, the rusb handle stays in [`Self`] so CFG_W + STAT share one
/// session (no re-enumerate / re-open between steps).
pub struct NativeFtdiMpsse {
    open: bool,
    #[cfg(feature = "usb-native")]
    session: Option<FtdiMpsseSession>,
    /// Selected VID/PID after successful open (detect honesty).
    pub opened_vid: Option<u16>,
    pub opened_pid: Option<u16>,
    pub opened_detail: String,
    /// How many times USB open+bitmode actually ran (idempotent `open_probe` hits do not increment).
    pub usb_open_count: u32,
    /// Last Helion STAT word from a successful live TDO parse (never invented).
    pub last_stat: Option<u32>,
}

impl std::fmt::Debug for NativeFtdiMpsse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("NativeFtdiMpsse");
        d.field("open", &self.open)
            .field("opened_vid", &self.opened_vid)
            .field("opened_pid", &self.opened_pid)
            .field("opened_detail", &self.opened_detail)
            .field("usb_open_count", &self.usb_open_count)
            .field("last_stat", &self.last_stat);
        #[cfg(feature = "usb-native")]
        {
            d.field("session_live", &self.session.is_some());
            if let Some(ref s) = self.session {
                d.field("session_xfer_count", &s.xfer_count)
                    .field("session_bus", &s.bus)
                    .field("session_addr", &s.address);
            }
        }
        d.finish()
    }
}

impl Default for NativeFtdiMpsse {
    fn default() -> Self {
        Self {
            open: false,
            #[cfg(feature = "usb-native")]
            session: None,
            opened_vid: None,
            opened_pid: None,
            opened_detail: String::new(),
            usb_open_count: 0,
            last_stat: None,
        }
    }
}

impl NativeFtdiMpsse {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Bulk xfers completed on the live session handle (0 if no session).
    pub fn session_xfer_count(&self) -> u32 {
        #[cfg(feature = "usb-native")]
        {
            self.session.as_ref().map(|s| s.xfer_count).unwrap_or(0)
        }
        #[cfg(not(feature = "usb-native"))]
        {
            0
        }
    }

    /// Drop the persistent USB handle (next `open_probe` will re-open).
    pub fn close_session(&mut self) {
        #[cfg(feature = "usb-native")]
        {
            self.session = None;
        }
        self.open = false;
        // Keep opened_* / last_stat for diagnostics; clear open flag only.
    }

    /// Whether this build includes the rusb MPSSE open path.
    pub fn usb_native_enabled() -> bool {
        cfg!(feature = "usb-native")
    }

    /// Build CFG_W + STAT opcode streams without touching USB (unit-test / dry encode).
    pub fn encode_cfg_w_and_stat(packets: &[u8]) -> Vec<u8> {
        let mut b = MpsseOpcodeBuilder::new();
        b.init_clock(0x0002);
        b.jtag_reset_to_idle();
        b.helion_cfg_w_packets(packets);
        // Trailing STAT in the bulk-OUT stream stays out-only; live DONE needs a
        // separate INOUT capture via encode_read_stat + parse_stat_tdo_mpsse.
        b.helion_read_stat_out_only();
        b.send_immediate();
        b.into_bytes()
    }

    /// Reset the chain and capture the 32-bit DR nearest TDO. No IR shift:
    /// Test-Logic-Reset selects IDCODE on every IEEE 1149.1 TAP, so this
    /// reads any chip without sending it a Helion opcode.
    pub fn encode_read_idcode() -> Vec<u8> {
        let mut b = MpsseOpcodeBuilder::new();
        b.init_clock(0x0002);
        b.jtag_reset_to_idle();
        b.helion_shift_dr_u32_capture(0);
        b.send_immediate();
        b.into_bytes()
    }

    /// Build IR_STAT + DR opcode stream (no USB).
    pub fn encode_read_stat() -> Vec<u8> {
        let mut b = MpsseOpcodeBuilder::new();
        b.init_clock(0x0002);
        b.jtag_reset_to_idle();
        b.helion_read_stat();
        b.send_immediate();
        b.into_bytes()
    }
}

impl HadUsbTransport for NativeFtdiMpsse {
    fn name(&self) -> &'static str {
        "native-ftdi-mpsse"
    }

    fn open_probe(&mut self) -> Result<(), NativeUsbError> {
        #[cfg(not(feature = "usb-native"))]
        {
            return Err(NativeUsbError::NotImplemented(
                "FTDI MPSSE path requires helion-hw feature usb-native (rusb); \
                 without it native program stays NotImplemented → use --cable ofl|usb|auto \
                 or --cable mpsse-sim for sim fabric CFG_W+STAT",
            ));
        }
        #[cfg(feature = "usb-native")]
        {
            open_probe_rusb(self)
        }
    }

    fn program_hbits(&mut self, path: &Path, _flash: bool) -> Result<(), NativeUsbError> {
        // Validate empty / header-only HBIT BEFORE open_probe so doomed inputs
        // never claim the FTDI cable (share refuse_empty_bitstream with OFL/lab/overlay).
        let bytes = std::fs::read(path)
            .map_err(|e| NativeUsbError::Io(format!("read {}: {e}", path.display())))?;
        if bytes.is_empty() {
            return Err(NativeUsbError::Io(format!(
                "{ERR_CODE_EMPTY_BITSTREAM}: empty bitstream — refusing native MPSSE program"
            )));
        }
        let mut want_idcode = None;
        if bytes.starts_with(b"HBIT") {
            match Bitstream::from_packets(&bytes) {
                Ok(bits) => {
                    crate::refuse_empty_bitstream(&bits).map_err(NativeUsbError::Io)?;
                    want_idcode = Some(bits.idcode);
                }
                Err(e) => {
                    return Err(NativeUsbError::Io(format!(
                        "native MPSSE: invalid .hbits: {e} — refusing invented STAT"
                    )));
                }
            }
        }
        // Open once (persistent session); CFG_W + STAT reuse the same handle.
        self.open_probe()?;
        let opcodes = Self::encode_cfg_w_and_stat(&bytes);
        #[cfg(feature = "usb-native")]
        {
            // Read the TAP's IDCODE before any Helion opcode goes out.
            let Some(want) = want_idcode else {
                return Err(NativeUsbError::Io(format!(
                    "native MPSSE loads Helion .hbits only: {} has no HBIT header, so the target IDCODE is unknown",
                    path.display()
                )));
            };
            let tdo = self.xfer_inout(&Self::encode_read_idcode(), STAT_CAPTURE_TDO_LEN)?;
            check_tap_idcode(&tdo, want)?;
            let open_before = self.usb_open_count;
            let xfer_before = self.session_xfer_count();
            let stat_ops = Self::encode_read_stat();
            self.xfer_out_only(&opcodes)?;
            match self.xfer_inout(&stat_ops, STAT_CAPTURE_TDO_LEN) {
                Ok(tdo) => match parse_stat_tdo_mpsse(&tdo) {
                    Ok(word) if stat_word_done(word) => {
                        // Session must not have re-opened between CFG_W and STAT.
                        if self.usb_open_count != open_before {
                            return Err(NativeUsbError::Io(
                                "native MPSSE: session re-opened mid program (handle thrash) — refusing DONE"
                                    .into(),
                            ));
                        }
                        if self.session_xfer_count() < xfer_before + 2 {
                            return Err(NativeUsbError::Io(
                                "native MPSSE: expected ≥2 session xfers (CFG_W+STAT) on persistent handle"
                                    .into(),
                            ));
                        }
                        self.last_stat = Some(word);
                        Ok(())
                    }
                    Ok(word) => {
                        self.last_stat = Some(word);
                        Err(NativeUsbError::Io(format!(
                            "native MPSSE: STAT TDO parsed {word:#010x} but DONE=0 \
                             (vid={:#06x} pid={:#06x} {}; session_xfers={}); refusing DONE",
                            self.opened_vid.unwrap_or(0),
                            self.opened_pid.unwrap_or(0),
                            self.opened_detail,
                            self.session_xfer_count()
                        )))
                    }
                    Err(e) => Err(NativeUsbError::Io(format!(
                        "native MPSSE: CFG_W opcodes sent on persistent session; STAT TDO parse failed: {e} \
                         (vid={:#06x} pid={:#06x}) — refusing invented DONE",
                        self.opened_vid.unwrap_or(0),
                        self.opened_pid.unwrap_or(0)
                    ))),
                },
                Err(e) => Err(NativeUsbError::Io(format!(
                    "native MPSSE: wrote {} opcode bytes on persistent FTDI session \
                     vid={:#06x} pid={:#06x} ({}; open_count={} xfers={}); \
                     STAT TDO bulk-IN failed ({e}) — refusing DONE (no invented STAT). \
                     Use --cable mpsse-sim for sim fabric STAT, or OFL for programmer-ok \
                     without TAP_readback",
                    opcodes.len(),
                    self.opened_vid.unwrap_or(0),
                    self.opened_pid.unwrap_or(0),
                    self.opened_detail,
                    self.usb_open_count,
                    self.session_xfer_count()
                ))),
            }
        }
        #[cfg(not(feature = "usb-native"))]
        {
            let _ = (opcodes, want_idcode);
            Err(NativeUsbError::NotImplemented(
                "usb-native off — native MPSSE program unavailable",
            ))
        }
    }

    fn read_stat(&mut self) -> Result<Option<u32>, NativeUsbError> {
        self.open_probe()?;
        let opcodes = Self::encode_read_stat();
        #[cfg(feature = "usb-native")]
        {
            match self.xfer_inout(&opcodes, STAT_CAPTURE_TDO_LEN) {
                Ok(tdo) => match parse_stat_tdo_mpsse(&tdo) {
                    Ok(word) => {
                        self.last_stat = Some(word);
                        Ok(Some(word))
                    }
                    Err(e) => Err(NativeUsbError::Io(format!(
                        "native MPSSE: STAT TDO parse failed after IN ({e}); probe: {} \
                         — no invented STAT",
                        self.opened_detail
                    ))),
                },
                Err(e) => Err(NativeUsbError::Io(format!(
                    "native MPSSE: STAT capture stream ({} bytes) on persistent session but TDO bulk-IN \
                     failed ({e}); probe: {} — returning no STAT (refusing invented DONE)",
                    opcodes.len(),
                    self.opened_detail
                ))),
            }
        }
        #[cfg(not(feature = "usb-native"))]
        {
            let _ = opcodes;
            Err(NativeUsbError::NotImplemented(
                "TAP STAT readback over native USB requires usb-native + live FTDI/Helion TAP",
            ))
        }
    }
}

#[cfg(feature = "usb-native")]
impl NativeFtdiMpsse {
    /// Bulk OUT on the persistent session handle (no re-open).
    fn xfer_out_only(&mut self, opcodes: &[u8]) -> Result<(), NativeUsbError> {
        let session = self.session.as_mut().ok_or_else(|| {
            NativeUsbError::Io(
                "native MPSSE: no persistent session for bulk OUT (open_probe first)".into(),
            )
        })?;
        let timeout = std::time::Duration::from_millis(1000);
        session
            .handle
            .write_bulk(0x02, opcodes, timeout)
            .map_err(|e| NativeUsbError::Io(format!("MPSSE bulk OUT (session): {e}")))?;
        session.xfer_count = session.xfer_count.saturating_add(1);
        Ok(())
    }

    /// Bulk OUT then IN on the persistent session handle (no re-open).
    fn xfer_inout(&mut self, opcodes: &[u8], read_len: usize) -> Result<Vec<u8>, NativeUsbError> {
        if read_len == 0 {
            return Err(NativeUsbError::Io(
                "xfer_inout: read_len=0 (refusing empty TDO as STAT)".into(),
            ));
        }
        let session = self.session.as_mut().ok_or_else(|| {
            NativeUsbError::Io(
                "native MPSSE: no persistent session for bulk INOUT (open_probe first)".into(),
            )
        })?;
        let timeout = std::time::Duration::from_millis(1000);
        session
            .handle
            .write_bulk(0x02, opcodes, timeout)
            .map_err(|e| NativeUsbError::Io(format!("MPSSE bulk OUT (session): {e}")))?;
        let mut buf = vec![0u8; read_len];
        // FT2232H channel A bulk IN is typically 0x81.
        let n = session
            .handle
            .read_bulk(0x81, &mut buf, timeout)
            .map_err(|e| NativeUsbError::Io(format!("MPSSE bulk IN (session): {e}")))?;
        if n < read_len {
            return Err(NativeUsbError::Io(format!(
                "MPSSE bulk IN short read: {n}/{read_len} (no invented STAT)"
            )));
        }
        buf.truncate(read_len);
        session.xfer_count = session.xfer_count.saturating_add(1);
        Ok(buf)
    }
}

#[cfg(feature = "usb-native")]
fn open_probe_rusb(this: &mut NativeFtdiMpsse) -> Result<(), NativeUsbError> {
    // Idempotent: keep the live handle (no reopen thrash).
    if this.open && this.session.is_some() {
        return Ok(());
    }
    // Stale open flag without handle — recover by clearing.
    if this.open && this.session.is_none() {
        this.open = false;
    }
    let scan = enumerate_ftdi();
    if scan.probes.is_empty() {
        return Err(NativeUsbError::Io(format!(
            "{ERR_CODE_USB_0}: no FTDI (VID {:#06x}) device enumerated — cannot open native MPSSE \
             (honest: no device, no STAT). {}",
            FTDI_VID, scan.note
        )));
    }
    // Prefer FT2232H dual-PID, else first FTDI.
    let target = scan
        .probes
        .iter()
        .find(|p| p.pid == FTDI_PID_FT2232H)
        .unwrap_or(&scan.probes[0]);
    let detail = target.detail();
    match open_ftdi_mpsse_session(target.bus, target.address, target.vid, target.pid) {
        Ok(session) => {
            this.open = true;
            this.session = Some(session);
            this.opened_vid = Some(target.vid);
            this.opened_pid = Some(target.pid);
            this.opened_detail = detail;
            this.usb_open_count = this.usb_open_count.saturating_add(1);
            Ok(())
        }
        Err(e) => Err(NativeUsbError::Io(format!(
            "FTDI MPSSE open failed for {} — {e} (no STAT invented)",
            detail
        ))),
    }
}

#[cfg(feature = "usb-native")]
fn open_ftdi_mpsse_session(
    bus: u8,
    address: u8,
    vid: u16,
    pid: u16,
) -> Result<FtdiMpsseSession, String> {
    let devices = rusb::devices().map_err(|e| format!("rusb devices(): {e}"))?;
    let mut found = None;
    for dev in devices.iter() {
        if dev.bus_number() != bus || dev.address() != address {
            continue;
        }
        let desc = dev
            .device_descriptor()
            .map_err(|e| format!("device_descriptor: {e}"))?;
        if desc.vendor_id() != vid || desc.product_id() != pid {
            continue;
        }
        found = Some(dev);
        break;
    }
    let dev = found.ok_or_else(|| {
        format!("device bus={bus} addr={address} vid={vid:#06x} pid={pid:#06x} disappeared")
    })?;
    let mut handle = dev
        .open()
        .map_err(|e| format!("open: {e} (check udev/permissions)"))?;
    // FT2232H interface 0 (MPSSE A).
    let iface = 0u8;
    handle
        .claim_interface(iface)
        .map_err(|e| format!("claim_interface({iface}): {e}"))?;
    // Reset + bitmode MPSSE.
    ftdi_reset(&mut handle)?;
    ftdi_set_bitmode(&mut handle, 0x00, BITMODE_RESET)?;
    ftdi_set_bitmode(&mut handle, 0x0b, BITMODE_MPSSE)?;
    Ok(FtdiMpsseSession {
        handle,
        bus,
        address,
        _iface: iface,
        xfer_count: 0,
    })
}

#[cfg(feature = "usb-native")]
fn ftdi_reset(handle: &mut rusb::DeviceHandle<rusb::GlobalContext>) -> Result<(), String> {
    // SIO_RESET_REQUEST, wValue=0 (reset snooper)
    handle
        .write_control(
            rusb::request_type(
                rusb::Direction::Out,
                rusb::RequestType::Vendor,
                rusb::Recipient::Device,
            ),
            SIO_RESET_REQUEST,
            0,
            1, // channel A (interface index + 1 for some FTDI)
            &[],
            std::time::Duration::from_millis(500),
        )
        .map_err(|e| format!("FTDI reset: {e}"))?;
    Ok(())
}

#[cfg(feature = "usb-native")]
fn ftdi_set_bitmode(
    handle: &mut rusb::DeviceHandle<rusb::GlobalContext>,
    mask: u8,
    mode: u8,
) -> Result<(), String> {
    let value = u16::from(mask) | (u16::from(mode) << 8);
    handle
        .write_control(
            rusb::request_type(
                rusb::Direction::Out,
                rusb::RequestType::Vendor,
                rusb::Recipient::Device,
            ),
            SIO_SET_BITMODE_REQUEST,
            value,
            1,
            &[],
            std::time::Duration::from_millis(500),
        )
        .map_err(|e| format!("FTDI set_bitmode mode={mode:#x}: {e}"))?;
    Ok(())
}

/// Try native FTDI MPSSE program. Feature-off → NotImplemented; no device → Io.
///
/// On success, Helion STAT DONE=1 was parsed from live TDO on a persistent session.
pub fn try_native_mpsse_program(path: &Path, flash: bool) -> Result<(), NativeUsbError> {
    try_native_mpsse_program_stat(path, flash).map(|_| ())
}

/// Like [`try_native_mpsse_program`], returning the validated STAT word (DONE=1).
pub fn try_native_mpsse_program_stat(path: &Path, flash: bool) -> Result<u32, NativeUsbError> {
    let mut t = NativeFtdiMpsse::new();
    // program_hbits validates empty/HBIT before open_probe — do not claim cable first.
    t.program_hbits(path, flash)?;
    t.last_stat.ok_or_else(|| {
        NativeUsbError::Io(
            "native MPSSE: program Ok but last_stat missing — refusing invented STAT".into(),
        )
    })
}

/// Report returned by UG470 7-series JTAG programming (`MpsseSim` or `NativeUsb`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X7ProgramReport {
    pub part: String,
    pub idcode: u32,
    pub chain: Vec<ChainDevice>,
    pub pl_index: usize,
    pub stat_word: u32,
    pub done: bool,
    pub init_b: bool,
    pub crc_err: bool,
    pub id_err: bool,
    pub payload_bytes: usize,
    pub ir_scans: usize,
    pub dr_scans: usize,
    pub bytes_out: usize,
    pub bytes_in: usize,
    pub shutdown_added: bool,
}

/// Strip the `.bit` header and patch in the `G87` `CMD=SHUTDOWN` preamble,
/// returning the raw configuration body starting at dummy/sync words.
pub fn x7_bit_payload_with_shutdown(bit: &[u8]) -> Result<Vec<u8>, String> {
    if bit.is_empty() {
        return Err(format!("{ERR_CODE_EMPTY_BITSTREAM}: empty 7-series .bit stream"));
    }
    let patched = crate::x7_bit_with_shutdown(bit)?;
    let mut i = 13usize;
    let len_at = loop {
        let Some(&key) = patched.get(i) else {
            return Err("x7 payload: missing 'e' section in .bit header".into());
        };
        if key == b'e' {
            break i + 1;
        }
        let Some(n) = patched.get(i + 1..i + 3) else {
            return Err("x7 payload: truncated .bit header".into());
        };
        i += 3 + usize::from(u16::from_be_bytes([n[0], n[1]]));
    };
    let Some(n) = patched.get(len_at..len_at + 4) else {
        return Err("x7 payload: missing 'e' payload length".into());
    };
    let body = len_at + 4;
    let data_len = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
    if patched.len().saturating_sub(body) != data_len || data_len == 0 {
        return Err("x7 payload: invalid .bit payload length".into());
    }
    Ok(patched[body..].to_vec())
}

/// Swap bits within every byte (`MSB <-> LSB`) for UG470 JTAG `CFG_IN` / `CFG_OUT`.
pub fn x7_bit_swap_bytes(data: &[u8]) -> Vec<u8> {
    data.iter().map(|b| b.reverse_bits()).collect()
}

/// Encode UG470 bit-swapped packets that read the 7-series `STAT` register
/// (`SYNC` -> `NOOP` -> `Type1 READ STAT 1 word` -> `NOOP` -> `NOOP` + flush byte).
pub fn x7_encode_stat_read_packets() -> Vec<u8> {
    let words: [u32; 5] = [
        0xAA99_5566, // SYNC
        0x2000_0000, // NOOP
        0x2800_E001, // Type-1 READ STAT (reg 7, 1 word)
        0x2000_0000, // NOOP
        0x2000_0000, // NOOP
    ];
    let mut raw = Vec::with_capacity(words.len() * 4 + 1);
    for w in words {
        raw.extend_from_slice(&w.to_be_bytes());
    }
    raw.push(0xFF);
    x7_bit_swap_bytes(&raw)
}

/// Decode 4 JTAG-captured `CFG_OUT` bytes into the 32-bit UG470 `STAT` register word.
pub fn x7_decode_stat_word_bytes(captured: &[u8]) -> Result<u32, String> {
    if captured.len() < 4 {
        return Err(format!("x7 STAT decode: expected 4 bytes, got {}", captured.len()));
    }
    let unswapped = [
        captured[0].reverse_bits(),
        captured[1].reverse_bits(),
        captured[2].reverse_bits(),
        captured[3].reverse_bits(),
    ];
    Ok(u32::from_be_bytes(unswapped))
}

fn x7_read_stat_via_cfg<P: MpssePort>(eng: &mut JtagEngine<P>) -> Result<u32, String> {
    let pkt = x7_encode_stat_read_packets();
    eng.shift_ir(u64::from(X7_IR_CFG_IN))?;
    eng.shift_dr(&pkt, pkt.len() * 8, false)?;
    eng.shift_ir(u64::from(X7_IR_CFG_OUT))?;
    let raw = eng.shift_dr(&[0u8; 4], 32, true)?;
    x7_decode_stat_word_bytes(&raw)
}

/// Execute the full UG470 7-series JTAG configuration sequence over [`JtagEngine`]:
/// 1. Select 7-series PL TAP (leaving ARM DAP / chain neighbours in BYPASS `0xF`).
/// 2. Verify Xilinx `IDCODE` (`0x09`).
/// 3. Issue `JPROGRAM` (`0x0B`) and clock `Run-Test/Idle` to clear configuration state (`G87`).
/// 4. Poll `INIT_B` via Capture-IR (`bit 4`) and `STAT` (`CFG_IN`+`CFG_OUT`) until `INIT_B=1`.
/// 5. Load bit-swapped `.bit` frames (with `CMD=SHUTDOWN` preamble) via `CFG_IN` (`0x05`).
/// 6. Issue `JSTART` (`0x0C`) + `Run-Test/Idle` startup clocks.
/// 7. Read back `STAT` via `CFG_IN`+`CFG_OUT` (`0x04`) and verify `DONE=1`, `INIT_B=1`, `CRC_ERR=0`.
pub fn x7_program_engine<P: MpssePort>(
    eng: &mut JtagEngine<P>,
    part: &str,
    bit: &[u8],
) -> Result<X7ProgramReport, String> {
    let payload = x7_bit_payload_with_shutdown(bit)?;
    let mut swapped_payload = x7_bit_swap_bytes(&payload);
    // Append trailing dummy word + pad so multi-device chains flush cleanly into PL.
    swapped_payload.extend_from_slice(&x7_bit_swap_bytes(&0x2000_0000u32.to_be_bytes()));
    swapped_payload.push(0xFF);

    let pl_idx = eng
        .x7_pl_target_index()
        .ok_or_else(|| format!("x7 JTAG: no Xilinx 7-series 6-bit PL TAP found in chain {:?}", eng.chain()))?;
    eng.select_target(pl_idx)?;

    eng.shift_ir(u64::from(X7_IR_IDCODE))?;
    let idcode = eng.shift_dr_u32(0)?;
    if (idcode & 0x0FFF) != 0x093 {
        return Err(format!(
            "x7 JTAG: unexpected IDCODE {idcode:#010x} at chain index {pl_idx} (expected Xilinx 0x*093)"
        ));
    }

    // G87: JPROGRAM clears existing PL state and pulses INIT_B low until memory clears.
    eng.shift_ir(u64::from(X7_IR_JPROGRAM))?;
    eng.run_test(if eng.port().is_mock() { 32 } else { 10_000 })?;

    let mut init_ready = false;
    for _ in 0..32 {
        let ir_cap = eng.shift_ir(u64::from(X7_IR_CFG_IN))?;
        let st = x7_read_stat_via_cfg(eng)?;
        let ir_init_b = (ir_cap & (1 << 4)) != 0;
        let stat_init_b = (st & X7_STAT_INIT_B) != 0;
        if ir_init_b && stat_init_b {
            init_ready = true;
            break;
        }
        eng.run_test(64)?;
    }
    if !init_ready {
        return Err("x7 JTAG: INIT_B failed to go high after JPROGRAM".into());
    }

    // CFG_IN: shift bit-swapped configuration frames.
    eng.shift_ir(u64::from(X7_IR_CFG_IN))?;
    eng.shift_dr(&swapped_payload, swapped_payload.len() * 8, false)?;
    eng.flush()?;

    // JSTART: run startup sequence in Run-Test/Idle.
    eng.shift_ir(u64::from(X7_IR_JSTART))?;
    eng.run_test(if eng.port().is_mock() { 32 } else { 2_000 })?;

    // Readback STAT via CFG_IN + CFG_OUT and verify DONE / INIT_B / CRC_ERR / ID_ERR.
    let stat_word = x7_read_stat_via_cfg(eng)?;
    let _ = eng.bypass_all();

    let done = (stat_word & X7_STAT_DONE) != 0;
    let init_b = (stat_word & X7_STAT_INIT_B) != 0;
    let crc_err = (stat_word & X7_STAT_CRC_ERR) != 0;
    let id_err = (stat_word & X7_STAT_ID_ERR) != 0;

    if crc_err {
        return Err(format!("x7 JTAG: STAT {stat_word:#010x} reports CRC_ERROR"));
    }
    if id_err {
        return Err(format!("x7 JTAG: STAT {stat_word:#010x} reports ID_ERROR"));
    }
    if !init_b {
        return Err(format!("x7 JTAG: STAT {stat_word:#010x} reports INIT_B low"));
    }
    if !done {
        return Err(format!(
            "x7 JTAG: STAT {stat_word:#010x} after JSTART — DONE low"
        ));
    }

    Ok(X7ProgramReport {
        part: part.to_string(),
        idcode,
        chain: eng.chain().to_vec(),
        pl_index: pl_idx,
        stat_word,
        done,
        init_b,
        crc_err,
        id_err,
        payload_bytes: payload.len(),
        ir_scans: eng.stats.ir_scans,
        dr_scans: eng.stats.dr_scans,
        bytes_out: eng.stats.bytes_out,
        bytes_in: eng.stats.bytes_in,
        shutdown_added: true,
    })
}

/// Pure encoder producing a UG470 7-series MPSSE byte stream (`JPROGRAM` +
/// `CFG_IN` + `JSTART` + `CFG_IN READ STAT` + `CFG_OUT`) with optional 4-bit `0xF`
/// ARM DAP bypass upstream. Used to inspect raw MPSSE opcodes; live USB and
/// `mpsse-sim` programming execute through [`x7_program_engine`].
pub fn x7_encode_program_mpsse_stream(bit: &[u8], with_arm_dap: bool) -> Result<Vec<u8>, String> {
    let payload = x7_bit_payload_with_shutdown(bit)?;
    let swapped = x7_bit_swap_bytes(&payload);
    let stat_req_swapped = x7_bit_swap_bytes(&x7_encode_stat_read_packets());
    let mut cmd = MpsseCmd::new();
    cmd.jtag_init_with(mpsse::divisor_for_hz(15_000_000), mpsse::CablePins::GENERIC);
    // Enter Run-Test/Idle once at the beginning; subsequent IR/DR scans transition
    // cleanly from Idle without asserting Test-Logic-Reset between steps.
    cmd.tms(0b01_1111, 6, false, false);
    let shift_ir_6 = |cmd: &mut MpsseCmd, ir6: u8| {
        // Idle -> Shift-IR (0b0011 LSB-first: 1, 1, 0, 0)
        cmd.tms(0b0011, 4, false, false);
        if with_arm_dap {
            cmd.data_bits(ir6 & 0x3F, 6, false);
            cmd.data_bits(ARM_DAP_IR_BYPASS, 3, false);
            cmd.tms(0b011, 3, true, false);
        } else {
            cmd.data_bits(ir6 & 0x1F, 5, false);
            cmd.tms(0b011, 3, (ir6 >> 5) & 1 == 1, false);
        }
    };
    let shift_dr_bytes_out = |cmd: &mut MpsseCmd, data: &[u8]| {
        cmd.tms(0b001, 3, false, false);
        if data.len() > 1 {
            cmd.data_bytes(&data[..data.len() - 1], false);
        }
        let last = *data.last().unwrap_or(&0);
        cmd.data_bits(last, 7, false);
        cmd.tms(0b011, 3, (last >> 7) & 1 == 1, false);
    };
    shift_ir_6(&mut cmd, X7_IR_JPROGRAM);
    cmd.tms(0, 7, false, false);
    shift_ir_6(&mut cmd, X7_IR_CFG_IN);
    shift_dr_bytes_out(&mut cmd, &swapped);
    shift_ir_6(&mut cmd, X7_IR_JSTART);
    cmd.tms(0, 7, false, false);
    shift_ir_6(&mut cmd, X7_IR_CFG_IN);
    shift_dr_bytes_out(&mut cmd, &stat_req_swapped);
    shift_ir_6(&mut cmd, X7_IR_CFG_OUT);
    cmd.tms(0b001, 3, false, false);
    cmd.data_bytes(&[0; 3], true);
    cmd.data_bits(0, 7, true);
    cmd.tms(0b011, 3, false, true);
    cmd.send_immediate();
    Ok(cmd.bytes().to_vec())
}

/// Program a 7-series `.bit` over the in-process `MockFtdi` MPSSE simulator
/// (`--cable mpsse-sim`) executing the full UG470 JTAG sequence.
pub fn program_x7_mpsse_sim(part: &str, bit: &[u8]) -> Result<X7ProgramReport, String> {
    let port = crate::mock_ftdi::MockFtdi::x7_for_part(part);
    let mut eng = JtagEngine::open(port, 15_000_000)?;
    let report = x7_program_engine(&mut eng, part, bit)?;
    let tap = eng
        .port()
        .x7_tap()
        .ok_or("x7 mpsse-sim: missing simulated X7Tap")?;
    if !tap.shutdown_cmd_seen || tap.jprogram_count == 0 || tap.jstart_count == 0 || !tap.done {
        return Err(format!(
            "x7 mpsse-sim verification incomplete: shutdown={} jprogram={} jstart={} done={}",
            tap.shutdown_cmd_seen, tap.jprogram_count, tap.jstart_count, tap.done
        ));
    }
    Ok(report)
}

/// Program a 7-series `.bit` over a native FTDI USB cable (`--cable native`)
/// executing the full UG470 JTAG sequence. Never invents `DONE` without a live device.
pub fn try_native_mpsse_program_x7(part: &str, bit: &[u8]) -> Result<X7ProgramReport, NativeUsbError> {
    let _ = x7_bit_payload_with_shutdown(bit).map_err(NativeUsbError::Io)?;
    #[cfg(not(feature = "usb-native"))]
    {
        let _ = part;
        Err(NativeUsbError::NotImplemented(
            "helion-hw built without usb-native feature",
        ))
    }
    #[cfg(feature = "usb-native")]
    {
        let port = crate::usb_ftdi::open_usb_ftdi(None, 'A').map_err(NativeUsbError::Io)?;
        let mut eng = JtagEngine::open(port, 15_000_000).map_err(NativeUsbError::Io)?;
        x7_program_engine(&mut eng, part, bit).map_err(NativeUsbError::Io)
    }
}

/// Human note for detect / HAD docs about native MPSSE vs OFL.
pub fn native_mpsse_status_note() -> String {
    if cfg!(feature = "usb-native") {
        let scan = enumerate_ftdi();
        if scan.probes.is_empty() {
            format!(
                "native_mpsse: usb-native ON; persistent FTDI session (open-once); 0 FTDI devices — open/program → Io (no invented STAT); STAT TDO decode mock-tested; OFL TAP_readback=none; mpsse-sim=sim fabric only. {}",
                scan.note
            )
        } else {
            format!(
                "native_mpsse: usb-native ON; {} FTDI probe(s) listed — persistent MPSSE session + INOUT STAT TDO parse; DONE only if live TDO parses with bit5=1. {}",
                scan.probes.len(),
                scan.note
            )
        }
    } else {
        "native_mpsse: usb-native OFF — NativeFtdiMpsse NotImplemented → OFL fallback; build with --features usb-native for persistent FTDI MPSSE session/opcode path".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeUsbError;

    #[test]
    fn mpsse_opcodes_encode_ir_stat_and_cfg_w_without_hardware() {
        let mut b = MpsseOpcodeBuilder::new();
        b.init_clock(2);
        b.jtag_reset_to_idle();
        b.helion_read_stat();
        let stat_ops = b.into_bytes();
        assert!(stat_ops.contains(&MPSSE_SET_CLK_DIVISOR));
        assert!(stat_ops.contains(&MPSSE_CLK_TMS_OUT_NEG_LSB));
        assert!(
            stat_ops.contains(&MPSSE_CLK_BITS_OUT_NEG_LSB)
                || stat_ops.contains(&MPSSE_CLK_BYTES_OUT_NEG_LSB)
        );
        // IR_STAT = 0b010010 — encoder must emit TMS/TDI activity (non-trivial length).
        assert!(
            stat_ops.len() > 16,
            "stat opcode stream too short: {}",
            stat_ops.len()
        );

        let packets = b"HBIT\x00\x01\x02\x03test-packets";
        let cfg = NativeFtdiMpsse::encode_cfg_w_and_stat(packets);
        assert!(
            cfg.len() > stat_ops.len(),
            "CFG_W stream should dwarf STAT-only"
        );
        assert!(
            cfg.contains(&MPSSE_CLK_BYTES_OUT_NEG_LSB) || cfg.contains(&MPSSE_CLK_BITS_OUT_NEG_LSB)
        );
        assert!(cfg.ends_with(&[MPSSE_SEND_IMMEDIATE]) || cfg.contains(&MPSSE_SEND_IMMEDIATE));
        // Must include IR_CFG_W path + IR_STAT path markers (TMS opcodes present twice+).
        let tms_count = cfg
            .iter()
            .filter(|&&x| x == MPSSE_CLK_TMS_OUT_NEG_LSB)
            .count();
        assert!(
            tms_count >= 4,
            "expected multiple TMS bursts, got {tms_count}"
        );
    }

    #[test]
    fn encode_read_stat_never_invents_stat_word() {
        // The encoder returns opcodes only — no u32 STAT. Callers must not treat
        // encode success as DONE.
        let ops = NativeFtdiMpsse::encode_read_stat();
        assert!(!ops.is_empty());
        // Sanity: no accidental 0xDEAD_BEEF / STARTUP pattern forced into stream as claim.
        // (Stream is opcodes+data; we just assert API returns Vec<u8>, not Option<u32>.)
        let _ = ops;
    }

    #[test]
    fn open_probe_honesty_feature_gate() {
        let mut t = NativeFtdiMpsse::new();
        let err = t.open_probe().unwrap_err();
        if cfg!(feature = "usb-native") {
            // No FTDI on this box → Io, never NotImplemented, never Ok/STAT.
            assert!(
                matches!(err, NativeUsbError::Io(_)),
                "usb-native + no device must be Io, got {err:?}"
            );
            let msg = err.to_string();
            assert!(
                msg.contains(crate::ERR_CODE_USB_0),
                "stable USB=0 code missing: {msg}"
            );
            assert!(
                msg.contains("no FTDI") || msg.contains("open failed") || msg.contains("Io"),
                "{msg}"
            );
            assert!(!msg.to_ascii_lowercase().contains("done=1"));
        } else {
            assert!(
                matches!(err, NativeUsbError::NotImplemented(_)),
                "feature off → NotImplemented, got {err:?}"
            );
        }
        assert!(!t.is_open());
    }

    #[test]
    fn try_native_mpsse_program_no_device_or_feature() {
        // Non-empty so empty-gate does not fire before open_probe / NotImplemented.
        let dir = std::env::temp_dir().join("helion-native-prog-honesty");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("nonzero.bin");
        std::fs::write(&path, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let err = try_native_mpsse_program(&path, false).unwrap_err();
        if cfg!(feature = "usb-native") {
            assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
            let msg = err.to_string();
            assert!(
                msg.contains(crate::ERR_CODE_USB_0),
                "stable USB=0 code missing: {msg}"
            );
            assert!(!msg.to_ascii_lowercase().contains("done=1"), "{msg}");
        } else {
            assert!(matches!(err, NativeUsbError::NotImplemented(_)), "{err:?}");
        }
    }

    #[test]
    fn status_note_mentions_ofl_and_had() {
        let n = native_mpsse_status_note();
        assert!(n.contains("native_mpsse"));
        assert!(
            n.contains("OFL")
                || n.contains("ofl")
                || n.contains("NotImplemented")
                || n.contains("FTDI"),
            "{n}"
        );
    }

    #[test]
    fn helion_ir_constants_used_in_encoder() {
        assert_eq!(IR_CFG_W, 0b010000);
        assert_eq!(IR_STAT, 0b010010);
        assert_eq!(IR_IDCODE, 0b000011);
        let mut b = MpsseOpcodeBuilder::new();
        b.helion_shift_ir(IR_CFG_W);
        let ops = b.into_bytes();
        assert!(ops.contains(&MPSSE_CLK_TMS_OUT_NEG_LSB));
    }

    #[test]
    fn encode_read_stat_uses_inout_capture_opcodes() {
        let ops = NativeFtdiMpsse::encode_read_stat();
        assert!(
            ops.contains(&MPSSE_CLK_BYTES_INOUT_LSB) || ops.contains(&MPSSE_CLK_BITS_INOUT_LSB),
            "STAT capture must request TDO via INOUT"
        );
        assert!(
            ops.contains(&MPSSE_CLK_TMS_INOUT_LSB),
            "last DR bit via TMS INOUT"
        );
        assert_eq!(STAT_CAPTURE_TDO_LEN, 5);
    }

    #[test]
    fn mock_stat_tdo_roundtrip_startup_and_reset() {
        for word in [
            helion_fabric::Stat::STARTUP_WORD,
            helion_fabric::Stat::RESET_WORD,
            0u32,
            0xA5A5_5A5A,
            0xFFFF_FFFF,
        ] {
            let packed = pack_mock_stat_tdo(word);
            let parsed = parse_stat_tdo_mpsse(&packed).expect("parse");
            assert_eq!(parsed, word, "roundtrip {word:#010x}");
        }
        let startup = pack_mock_stat_tdo(helion_fabric::Stat::STARTUP_WORD);
        let w = parse_stat_tdo_mpsse(&startup).unwrap();
        assert!(stat_word_done(w), "STARTUP_WORD must set DONE bit5");
        assert_eq!(w, helion_fabric::Stat::STARTUP_WORD);

        let reset = pack_mock_stat_tdo(helion_fabric::Stat::RESET_WORD);
        let r = parse_stat_tdo_mpsse(&reset).unwrap();
        assert!(!stat_word_done(r), "RESET_WORD must not set DONE");
    }

    #[test]
    fn legacy_stat_stream_parses_on_the_mock_ftdi() {
        use crate::jtag_engine::MpssePort;
        let d = helion_device::Device::load_part("HL10T-C32-1").unwrap();
        let mut m = crate::MockFtdi::helion(&d);
        m.set_bitmode(0x0B, 0x02).unwrap();
        // The legacy encoder's STAT capture, executed by the mock chip.
        m.write(&NativeFtdiMpsse::encode_read_stat()).unwrap();
        let tdo = m.read(STAT_CAPTURE_TDO_LEN).unwrap();
        assert_eq!(parse_stat_tdo_mpsse(&tdo).unwrap(), helion_fabric::Stat::RESET_WORD);
        let packed = pack_mock_stat_tdo(0x7F00_0000);
        assert_eq!(packed[3], 0xFE, "7 bits left-aligned at bit 1");
    }

    #[test]
    fn idcode_gate_refuses_a_zynq_and_passes_a_helion_tap() {
        use crate::jtag_engine::MpssePort;
        let d = helion_device::Device::load_part("HL10T-C32-1").unwrap();
        let read = |m: &mut crate::MockFtdi| {
            m.set_bitmode(0x0B, 0x02).unwrap();
            m.write(&NativeFtdiMpsse::encode_read_idcode()).unwrap();
            m.read(STAT_CAPTURE_TDO_LEN).unwrap()
        };
        // ZedBoard PL (xc7z020) alone on the chain: refused, both IDCODEs named.
        let mut zynq = crate::MockFtdi::with_chain(vec![crate::mock_ftdi::MockChainDevice::Generic(
            crate::mock_ftdi::GenericTap::new(Some(0x0372_7093), 6),
        )]);
        let err = check_tap_idcode(&read(&mut zynq), d.idcode).unwrap_err().to_string();
        assert!(err.contains("0x03727093") && err.contains("HL10T-C32-1") && err.contains("refusing"), "{err}");
        let mut helion = crate::MockFtdi::helion(&d);
        assert_eq!(check_tap_idcode(&read(&mut helion), d.idcode).unwrap(), d.idcode);
    }

    #[test]
    fn parse_stat_tdo_refuses_short_buffer() {
        let err = parse_stat_tdo_mpsse(&[0, 1, 2]).unwrap_err();
        assert!(err.contains("short") || err.contains("refusing"), "{err}");
        let err0 = parse_stat_tdo_mpsse(&[]).unwrap_err();
        assert!(
            err0.contains("refusing") || err0.contains("short"),
            "{err0}"
        );
    }

    #[test]
    fn persistent_session_lifecycle_without_device() {
        let mut t = NativeFtdiMpsse::new();
        assert!(!t.is_open());
        assert_eq!(t.usb_open_count, 0);
        assert_eq!(t.session_xfer_count(), 0);
        assert!(t.last_stat.is_none());
        let err = t.open_probe().unwrap_err();
        if cfg!(feature = "usb-native") {
            assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
            assert!(!t.is_open());
            assert_eq!(
                t.usb_open_count, 0,
                "failed open must not count as session open"
            );
            assert_eq!(t.session_xfer_count(), 0);
        } else {
            assert!(matches!(err, NativeUsbError::NotImplemented(_)), "{err:?}");
        }
        // close_session is safe when never opened
        t.close_session();
        assert!(!t.is_open());
        assert_eq!(t.session_xfer_count(), 0);
        // Idempotent close
        t.close_session();
        assert!(!t.is_open());
    }

    #[test]
    fn status_note_mentions_persistent_session() {
        let n = native_mpsse_status_note();
        assert!(
            n.contains("persistent") || n.contains("session") || n.contains("NotImplemented"),
            "{n}"
        );
    }

    #[test]
    fn program_hbits_refuses_empty_before_open_probe() {
        let dir = std::env::temp_dir().join("helion-native-empty-before-open");
        let _ = std::fs::create_dir_all(&dir);
        let zero = dir.join("zero.hbits");
        std::fs::write(&zero, b"").unwrap();
        let mut t = NativeFtdiMpsse::new();
        let err = t.program_hbits(&zero, false).unwrap_err();
        assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains(ERR_CODE_EMPTY_BITSTREAM),
            "stable empty code missing: {msg}"
        );
        assert!(msg.to_ascii_lowercase().contains("empty"), "{msg}");
        assert_eq!(t.usb_open_count, 0, "0-byte must not claim cable");
        assert!(!t.is_open());

        let empty_hbit = dir.join("empty-frames.hbits");
        let dev = helion_device::Device::load_part("HL10T-C32-1").unwrap();
        std::fs::write(&empty_hbit, &Bitstream::empty(&dev).packets).unwrap();
        let mut t2 = NativeFtdiMpsse::new();
        let err2 = t2.program_hbits(&empty_hbit, false).unwrap_err();
        assert!(matches!(err2, NativeUsbError::Io(_)), "{err2:?}");
        let msg2 = err2.to_string();
        assert!(
            msg2.contains(ERR_CODE_EMPTY_BITSTREAM),
            "stable empty code missing: {msg2}"
        );
        assert!(
            msg2.to_ascii_lowercase()
                .contains("empty bitstream refused")
                || msg2.to_ascii_lowercase().contains("refusing done on empty"),
            "{msg2}"
        );
        assert_eq!(
            t2.usb_open_count, 0,
            "header-only HBIT must not claim cable"
        );
        assert!(!t2.is_open());
        assert!(!msg2.to_ascii_lowercase().contains("done=1"), "{msg2}");
    }

    #[test]
    fn try_native_mpsse_program_stat_no_device_honesty() {
        // Non-empty path so empty-gate does not fire before open_probe / NotImplemented.
        let dir = std::env::temp_dir().join("helion-native-stat-honesty");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("nonzero.bin");
        std::fs::write(&path, b"not-hbit-but-non-empty-for-open-honesty").unwrap();
        let err = try_native_mpsse_program_stat(&path, false).unwrap_err();
        if cfg!(feature = "usb-native") {
            assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
        } else {
            assert!(matches!(err, NativeUsbError::NotImplemented(_)), "{err:?}");
        }
    }

    fn make_synthetic_x7_bit() -> Vec<u8> {
        let mut body = Vec::new();
        let push_u32 = |buf: &mut Vec<u8>, w: u32| buf.extend_from_slice(&w.to_be_bytes());
        push_u32(&mut body, 0xFFFF_FFFF);
        push_u32(&mut body, 0xAA99_5566); // SYNC
        push_u32(&mut body, 0x2000_0000); // NOOP
        push_u32(&mut body, 0x3000_8001); // WRITE CMD
        push_u32(&mut body, 0x0000_0007); // RCRC
        push_u32(&mut body, 0x2000_0000); // NOOP
        push_u32(&mut body, 0x3000_8001); // WRITE CMD
        push_u32(&mut body, 0x0000_0001); // WCFG
        push_u32(&mut body, 0x3000_4004); // Type-1 WRITE FDRI (4 words)
        for w in [0x1122_3344u32, 0x5566_7788, 0x99AA_BBCC, 0xDDEE_FF00] {
            push_u32(&mut body, w);
        }
        push_u32(&mut body, 0x3000_8001); // WRITE CMD
        push_u32(&mut body, 0x0000_000D); // DESYNC
        push_u32(&mut body, 0x2000_0000);

        let mut bit = vec![0u8; 13];
        bit.push(b'a');
        bit.extend_from_slice(&2u16.to_be_bytes());
        bit.extend_from_slice(b"d\0");
        bit.push(b'e');
        bit.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bit.extend_from_slice(&body);
        bit
    }

    #[test]
    fn x7_mpsse_sim_programs_zynq_chain_with_dap_bypass_jprogram_shutdown_and_stat() {
        let bit = make_synthetic_x7_bit();
        // Verify pure MPSSE byte-stream encoding contains expected opcodes and bit-swapped SYNC.
        let raw_stream = x7_encode_program_mpsse_stream(&bit, true).expect("encode stream");
        assert!(raw_stream.contains(&MPSSE_CLK_TMS_OUT_NEG_LSB));
        assert!(raw_stream.contains(&MPSSE_CLK_BYTES_OUT_NEG_LSB));
        assert!(raw_stream.contains(&MPSSE_CLK_BYTES_INOUT_LSB));
        assert!(raw_stream.contains(&MPSSE_SEND_IMMEDIATE));
        // 0xAA.reverse_bits() = 0x55, 0x99.reverse_bits() = 0x99, 0x55.reverse_bits() = 0xAA, 0x66.reverse_bits() = 0x66
        let swapped_sync = [0x55u8, 0x99, 0xAA, 0x66];
        assert!(
            raw_stream.windows(4).any(|w| w == swapped_sync),
            "MPSSE stream must carry bit-swapped 0xAA995566 sync word"
        );

        // Simulate a running ZedBoard PL with preloaded flops before reload (G87).
        let mut mock = crate::mock_ftdi::MockFtdi::zynq7();
        {
            let tap = mock.x7_tap_mut().unwrap();
            tap.preloaded_flops = true;
            tap.done = true;
            tap.gwe = true;
        }
        let mut eng = JtagEngine::open(mock, 15_000_000).expect("open zynq7 mock");
        assert_eq!(eng.chain().len(), 2, "PL + ARM DAP chain");
        assert_eq!(eng.chain()[0].ir_len, 6);
        assert_eq!(eng.chain()[1].ir_len, 4);

        let report = x7_program_engine(&mut eng, "xc7z020clg484-1", &bit).expect("x7 program");
        assert_eq!(report.idcode, 0x2372_7093);
        assert!(report.done && report.init_b && !report.crc_err && !report.id_err);
        assert!(report.stat_word & X7_STAT_DONE != 0);
        assert!(report.stat_word & X7_STAT_INIT_B != 0);
        assert!(report.shutdown_added);

        let tap = eng.port().x7_tap().unwrap();
        assert_eq!(tap.jprogram_count, 1, "JPROGRAM must issue to clear PL");
        assert_eq!(tap.jstart_count, 1, "JSTART must issue for startup");
        assert!(tap.shutdown_cmd_seen, "G87 SHUTDOWN packet must reach PL");
        assert!(tap.prev_state_cleared && !tap.preloaded_flops, "previous flops cleared");
        assert!(tap.cfg_words_received >= 12);
        assert!(tap.stat_reads >= 2);

        // Verify reverse chain ordering ([ARM DAP, PL]) also works cleanly.
        let mut rev_mock = crate::mock_ftdi::MockFtdi::with_chain(vec![
            crate::mock_ftdi::MockChainDevice::Generic(crate::mock_ftdi::GenericTap::new(
                Some(0x4BA0_0477),
                4,
            )),
            crate::mock_ftdi::MockChainDevice::Xilinx7(Box::new(
                crate::mock_ftdi::X7Tap::new(0x2372_7093),
            )),
        ]);
        rev_mock.x7_tap_mut().unwrap().preloaded_flops = true;
        let mut rev_eng = JtagEngine::open(rev_mock, 15_000_000).expect("open reverse chain");
        let rev_rep = x7_program_engine(&mut rev_eng, "xc7z020clg484-1", &bit).expect("reverse chain");
        assert!(rev_rep.done && rev_rep.init_b && !rev_rep.crc_err);
        assert!(!rev_eng.port().x7_tap().unwrap().preloaded_flops);
    }

    #[test]
    fn x7_native_program_without_hardware_fails_honestly_and_validates_empty() {
        let dir = std::env::temp_dir().join("helion-x7-native-honesty");
        let _ = std::fs::create_dir_all(&dir);
        let err = try_native_mpsse_program_x7("xc7z020clg484-1", b"").unwrap_err();
        assert!(matches!(err, NativeUsbError::Io(_)), "{err:?}");
        assert!(err.to_string().contains(ERR_CODE_EMPTY_BITSTREAM), "{err}");

        let bit = make_synthetic_x7_bit();
        let err2 = try_native_mpsse_program_x7("xc7z020clg484-1", &bit).unwrap_err();
        if cfg!(feature = "usb-native") {
            assert!(matches!(err2, NativeUsbError::Io(_)), "{err2:?}");
        } else {
            assert!(matches!(err2, NativeUsbError::NotImplemented(_)), "{err2:?}");
        }
    }
}
