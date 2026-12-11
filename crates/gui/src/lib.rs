//! `bpic-gui` as a library: the MCU device config and the per-link liveness
//! sweep. The Win32 window itself stays in the binary — but the *knowledge*
//! of how an MCU is judged online (open the port, send `<probe_cmd>\n`, wait
//! for `_done`) is shared, so the station console's MCU pane and the
//! standalone monitor can never disagree about what ONLINE means.

pub mod config;
#[cfg(windows)]
pub mod poll;
