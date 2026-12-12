//! Capability contracts (plan §2 `hal`): blocking I/O lives behind these
//! traits; implementations are per-adapter (cyg/tt/sim). No verdict here.

use bpic_domain::identity::{ChipIdentity, FixtureIdentity};
use bpic_domain::Result;

/// Raw byte transport for one fixture MCU port. One owner per port.
///
/// Implementations: [`windows::WinUartPort`] (serial COM, Windows) and
/// [`tcp::TcpLink`] (LAN/IP socket, any platform). The trait is the byte
/// contract only — the wire protocol lives in `crates/cyg`, transport-agnostic
/// (audit F6: the vendor runs one device API over tcp/serial/zmq,
/// `ZmqDevice.lua:31-35`). Each implementation states its own `purge_input`
/// semantics.
pub trait UartPort {
    /// Write exact bytes; the implementation must not add/strip newlines
    /// (plan §1: preserve UART bytes, never apply OS newline conversion).
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()>;
    /// Read available bytes (may return partial frames; callers buffer).
    fn read_bytes(&mut self, max: usize) -> Result<Vec<u8>>;
    /// Drop buffered *incoming* bytes so the next command starts from a clean
    /// channel: a late reply from a timed-out command can never be read as the
    /// answer to the next one (the `.NET DiscardInBuffer()` discipline the
    /// verified probe follows). A port with nothing queued succeeds trivially;
    /// a port that cannot purge says so by failing.
    fn purge_input(&mut self) -> Result<()>;
}

/// Read-only identity capability — the first engineering increment (plan §6).
pub trait IdentitySource {
    fn fixture_identity(&mut self) -> Result<FixtureIdentity>;
    fn chip_identity(&mut self) -> Result<ChipIdentity>;
}

/// Adapter metadata for preflight and station profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Cyg,
    Tt,
    Sim,
}

impl Adapter {
    pub fn as_str(&self) -> &'static str {
        match self {
            Adapter::Cyg => "cyg",
            Adapter::Tt => "tt",
            Adapter::Sim => "sim",
        }
    }
}

/// Windows raw-Win32 [`UartPort`] implementation (`cfg(windows)` only):
/// the engineering probe transport for the WIB fixture port. Byte-exact,
/// dependency-free, one owner per handle.
#[cfg(windows)]
pub mod windows;

/// TCP [`UartPort`] implementation (`ip:port` endpoints, any platform): the
/// LAN/IP transport for fixtures behind a device server. Byte-exact, std-only.
pub mod tcp;
