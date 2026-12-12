//! MCU device config and per-link liveness probing — the station's single
//! definition of ONLINE for a WIB/TIB link (open the port, send
//! `<probe_cmd>\n`, wait for `_done`).
//!
//! The console's MCU pane (view `5`) is the only surface that shows these
//! verdicts: the former standalone `bpic-gui` window was removed, and its
//! knowledge now lives here so there is exactly one probe implementation
//! and one config contract (`mcu_devices.toml`).

pub mod config;
#[cfg(windows)]
pub mod poll;