//! Windows raw-Win32 UART transport (plan §2 `hal`).
//!
//! One fixture MCU port per handle, byte-exact in both directions: the
//! [`UartPort`](crate::UartPort) contract says implementations must not
//! add/strip newlines, and neither does this one — it is a thin, honest
//! wrapper over `CreateFileW`/`ReadFile`/`WriteFile` with the DCB setup
//! the working probe scripts proved out (`.pi/wib-tt-probe.ps1`,
//! `.pi/wib-bridge.ps1`: 230400 8N1, no handshake, DTR+RTS asserted).
//!
//! Deliberately dependency-free: the kernel32 surface needed here is small
//! and stable, and the workspace builds offline. `read_bytes` is a *poll*
//! (returns whatever is buffered, possibly nothing); frame assembly and
//! deadlines belong to the caller, per the trait contract.

use std::ffi::c_void;
use std::ptr;

use bpic_domain::Result;

use crate::UartPort;

// --- Win32 constants (winbase.h / winnt.h / commapi.h) ---
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const PURGE_RXCLEAR: u32 = 0x0008;
/// `ReadFile` with this interval and a zero multiplier returns immediately
/// with whatever bytes are buffered — a pure poll, which is exactly the
/// `read_bytes` contract ("may return partial frames; callers buffer").
const READ_INTERVAL_POLL: u32 = 0xffff_ffff; // MAXDWORD

// DCB bitfield layout (commapi.h), LSB first:
//   bit 0      fBinary          (must be 1 for binary transfer)
//   bits 4-5   fDtrControl      (1 = DTR_CONTROL_ENABLE)
//   bits 12-13 fRtsControl      (1 = RTS_CONTROL_ENABLE)
// Everything else stays 0: 8N1, no flow control, no XON/XOFF.
const F_BINARY: u32 = 1 << 0;
const F_DTR_CONTROL_ENABLE: u32 = 1 << 4;
const F_RTS_CONTROL_ENABLE: u32 = 1 << 12;

/// `sizeof(DCB)` as the port driver expects it (commapi.h layout is frozen
/// at 28 bytes; note this differs from `size_of::<Dcb>()` below, which the
/// `align(8)` pads to 32 — the driver validates the *structure* size, so
/// 28 is what goes in the field).
const DCB_STRUCT_SIZE: u32 = 28;

/// `DCB` (commapi.h).
///
/// `#[repr(C, align(8))]` is deliberate: x64 `SetCommState` wants the
/// structure 8-byte aligned (the historical Win64 DCB pitfall), while the
/// field layout itself stays the C layout the driver reads.
#[repr(C, align(8))]
struct Dcb {
    dcb_length: u32,
    baud_rate: u32,
    f_bits: u32,
    w_reserved: u16,
    xon_lim: u16,
    xoff_lim: u16,
    byte_size: u8,
    parity: u8,
    stop_bits: u8,
    xon_char: u8,
    xoff_char: u8,
    error_char: u8,
    eof_char: u8,
    evt_char: u8,
    w_reserved1: u16,
}

/// `COMMTIMEOUTS` (commapi.h). Read side is a pure poll: with
/// `ReadIntervalTimeout = MAXDWORD` and a zero multiplier, `ReadFile`
/// returns immediately with whatever is buffered (possibly nothing), so
/// the caller owns the deadline. Write side gets a generous constant so a
/// stalled driver surfaces as an error instead of hanging the probe.
#[repr(C)]
struct CommTimeouts {
    read_interval_timeout: u32,
    read_total_timeout_multiplier: u32,
    read_total_timeout_constant: u32,
    write_total_timeout_multiplier: u32,
    write_total_timeout_constant: u32,
}

type Handle = *mut c_void;
const INVALID_HANDLE_VALUE: Handle = -1_isize as *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share_mode: u32,
        security: *const c_void,
        creation: u32,
        flags_and_attributes: u32,
        template: Handle,
    ) -> Handle;
    fn SetupComm(handle: Handle, in_queue_size: u32, out_queue_size: u32) -> i32;
    fn GetCommState(handle: Handle, dcb: *mut Dcb) -> i32;
    fn SetCommState(handle: Handle, dcb: *mut Dcb) -> i32;
    fn SetCommTimeouts(handle: Handle, timeouts: *const CommTimeouts) -> i32;
    fn ReadFile(
        handle: Handle,
        buffer: *mut u8,
        n_number_of_bytes_to_read: u32,
        n_number_of_bytes_read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn WriteFile(
        handle: Handle,
        buffer: *const u8,
        n_number_of_bytes_to_write: u32,
        n_number_of_bytes_written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn PurgeComm(handle: Handle, flags: u32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
}

/// How to open one fixture port. Defaults mirror the configuration every
/// working probe used against the WIB (`DtrEnable`/`RtsEnable` high, 8N1,
/// no handshake); the fixture answered on that setup, so it ships as the
/// default rather than something each caller re-discovers.
#[derive(Debug, Clone)]
pub struct UartConfig {
    /// e.g. `"COM3"`. A `\\.\` prefix is added automatically when missing
    /// (required for COM10+, harmless otherwise).
    pub port_name: String,
    /// e.g. `230400`.
    pub baud: u32,
    /// Assert DTR (DCB `fDtrControl = DTR_CONTROL_ENABLE`).
    pub dtr: bool,
    /// Assert RTS (DCB `fRtsControl = RTS_CONTROL_ENABLE`).
    pub rts: bool,
}

impl Default for UartConfig {
    fn default() -> Self {
        Self {
            port_name: "COM3".into(),
            baud: 230400,
            dtr: true,
            rts: true,
        }
    }
}

/// A blocking, byte-exact [`UartPort`](crate::UartPort) over one Windows
/// COM port. One owner per port, like every other implementation here.
pub struct WinUartPort {
    handle: Handle,
}

fn win32_error(op: &str) -> bpic_domain::Error {
    let code = unsafe { GetLastError() };
    format!("{op}: Win32 error {code} (0x{code:08X})").into()
}

fn check(ok: i32, op: &str) -> Result<()> {
    if ok == 0 {
        Err(win32_error(op))
    } else {
        Ok(())
    }
}

/// `COM3` → `\\.\COM3` (the prefix is required for COM10+ and always valid
/// for COM ports); anything already in `\\.\...` form is passed through.
fn dos_device_name(port: &str) -> String {
    let t = port.trim();
    if t.starts_with(r"\\.\") {
        return t.to_string();
    }
    if t.to_ascii_uppercase().starts_with("COM") {
        return format!(r"\\.\{t}");
    }
    t.to_string()
}

impl WinUartPort {
    /// Open and configure the port. Fails with the Win32 code when the port
    /// does not exist or another program holds it (the FTDI VCP allows one
    /// owner; a second open reports ERROR_ACCESS_DENIED).
    pub fn open(cfg: &UartConfig) -> Result<Self> {
        let name = dos_device_name(&cfg.port_name);
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(win32_error(&format!("CreateFileW({})", cfg.port_name)));
        }
        // 4 KiB driver queues each way: ample for one 64 KiB-capped frame
        // drained by a poll loop, and near the FTDI VCP defaults anyway.
        if let Err(e) = check(unsafe { SetupComm(handle, 4096, 4096) }, "SetupComm") {
            let _ = unsafe { CloseHandle(handle) };
            return Err(e);
        }

        let mut dcb = Dcb {
            dcb_length: 0,
            baud_rate: 0,
            f_bits: 0,
            w_reserved: 0,
            xon_lim: 0,
            xoff_lim: 0,
            byte_size: 0,
            parity: 0,
            stop_bits: 0,
            xon_char: 0,
            xoff_char: 0,
            error_char: 0,
            eof_char: 0,
            evt_char: 0,
            w_reserved1: 0,
        };
        if let Err(e) = check(unsafe { GetCommState(handle, &mut dcb) }, "GetCommState") {
            let _ = unsafe { CloseHandle(handle) };
            return Err(e);
        }
        dcb.dcb_length = DCB_STRUCT_SIZE;
        dcb.baud_rate = cfg.baud;
        dcb.byte_size = 8;
        dcb.parity = 0; // NOPARITY
        dcb.stop_bits = 0; // STOPBITS_1
        dcb.f_bits = F_BINARY
            | if cfg.dtr { F_DTR_CONTROL_ENABLE } else { 0 }
            | if cfg.rts { F_RTS_CONTROL_ENABLE } else { 0 };
        // Unused with flow control off, but keep the conventional values so
        // a driver that ever honours them sees sane data.
        dcb.xon_char = 0x11;
        dcb.xoff_char = 0x13;
        dcb.eof_char = 0x1a;
        if let Err(e) = check(unsafe { SetCommState(handle, &mut dcb) }, "SetCommState") {
            let _ = unsafe { CloseHandle(handle) };
            return Err(e);
        }

        let timeouts = CommTimeouts {
            read_interval_timeout: READ_INTERVAL_POLL,
            read_total_timeout_multiplier: 0,
            read_total_timeout_constant: 0,
            write_total_timeout_multiplier: 1,
            write_total_timeout_constant: 5_000,
        };
        if let Err(e) = check(
            unsafe { SetCommTimeouts(handle, &timeouts) },
            "SetCommTimeouts",
        ) {
            let _ = unsafe { CloseHandle(handle) };
            return Err(e);
        }

        Ok(Self { handle })
    }

    /// Drop buffered *incoming* bytes — the `.NET DiscardInBuffer()` /
    /// bridge equivalent: each command starts from a clean channel, so a
    /// late reply from a timed-out command can never be read as the answer
    /// to the next one.
    pub fn purge_input(&mut self) -> Result<()> {
        check(
            unsafe { PurgeComm(self.handle, PURGE_RXCLEAR) },
            "PurgeComm",
        )
    }
}

impl UartPort for WinUartPort {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let mut total = 0usize;
        while total < bytes.len() {
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    bytes[total..].as_ptr(),
                    (bytes.len() - total) as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(win32_error("WriteFile"));
            }
            if written == 0 {
                // The driver accepted the call but moved nothing: a stalled
                // port, never a silent success.
                return Err("WriteFile: driver wrote 0 bytes".into());
            }
            total += written as usize;
        }
        Ok(())
    }

    fn read_bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let cap = max.min(64 * 1024);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; cap];
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                cap as u32,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            // With the poll timeout configuration above, ReadFile fails only
            // on a real transport/driver error — a cable pulled mid-session
            // (ERROR_INVALID_HANDLE on the FTDI VCP) surfaces here instead of
            // masquerading as an empty read forever.
            return Err(win32_error("ReadFile"));
        }
        buf.truncate(read as usize);
        Ok(buf)
    }
}

impl Drop for WinUartPort {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_device_name_adds_the_nt_prefix_for_com_ports() {
        assert_eq!(dos_device_name("COM3"), r"\\.\COM3");
        assert_eq!(dos_device_name("com12"), r"\\.\com12");
        assert_eq!(dos_device_name(r"\\.\COM3"), r"\\.\COM3");
        assert_eq!(dos_device_name("  COM3  "), r"\\.\COM3");
    }

    #[test]
    fn dcb_struct_size_is_the_driver_frozen_28() {
        // The align(8) pads the Rust struct to 32, but the field the driver
        // validates must stay the canonical 28. If the layout ever drifts,
        // the constant and this test drift together — loudly.
        assert_eq!(DCB_STRUCT_SIZE, 28);
        assert_eq!(std::mem::size_of::<Dcb>(), 32); // alignment padding, documented
    }

    #[test]
    fn dcb_bit_positions_match_the_header() {
        // fBinary bit 0; fDtrControl bits 4-5 (value 1 => bit 4);
        // fRtsControl bits 12-13 (value 1 => bit 12).
        assert_eq!(F_BINARY, 0x0001);
        assert_eq!(F_DTR_CONTROL_ENABLE, 0x0010);
        assert_eq!(F_RTS_CONTROL_ENABLE, 0x1000);
        let both = F_BINARY | F_DTR_CONTROL_ENABLE | F_RTS_CONTROL_ENABLE;
        assert_eq!(both, 0x1011);
    }

    #[test]
    fn comm_timeouts_layout_is_the_five_dwords() {
        assert_eq!(std::mem::size_of::<CommTimeouts>(), 20);
    }
}
