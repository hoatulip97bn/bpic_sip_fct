//! Device configuration for the station's MCU links: how many links the PC
//! owns, and how each one is reached — a serial COM port or a LAN/IP
//! endpoint (`transport = "serial" | "tcp"`).
//!
//! The file is TOML (already a workspace dependency) and lives next to the
//! exe by default (`mcu_devices.toml`). One `[[mcu]]` entry == one link the
//! PC owns; the entry count *is* the configured link count. Saving
//! an edit hot-reloads the console (no restart).
//!
//! Why `transport` exists (audit F6 —
//! `docs/BPIC_CYG_Wire_Audit_and_Transports.md` §4): the fixture's wire
//! contract is transport-agnostic — the vendor runs one device API over
//! serial, TCP and ZMQ (`ZmqDevice.lua:31-35`) — so a station may reach the
//! same fixture over LAN when no COM cable is attached. The wire bytes do
//! not change; only the open story does.
//!
//! Station wiring: software → PC → COM3 → **one WIB → many TIBs**. The WIB
//! on COM3 is therefore the PC's one serial link; the TIBs sit *behind* the
//! WIB and are not PC serial ports, so they get no `[[mcu]]` entries. (The
//! vendor CYG machine was wired differently — one USB serial per slot,
//! `usbserial-MLB<hub><slot>` in `start_up.lua` — so the vendor bundle
//! carries no WIB fan-out protocol to copy; reaching an individual TIB
//! through the WIB stays unscripted until verified frames exist.)
//!
//! Online semantics come from the fixture contract, not guesswork: a link
//! counts as ONLINE when the port opens and the probe command's reply
//! contains the `_done` marker (CYG `SendDetectString`).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// `[device]` section — station-wide settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSec {
    /// Shown in the console header.
    pub name: String,
    /// Full sweep cadence in milliseconds (clamped to 200..=60_000).
    pub poll_interval_ms: u64,
    /// Per-MCU wait for the `_done` marker, in milliseconds.
    pub probe_timeout_ms: u64,
}

impl Default for DeviceSec {
    fn default() -> Self {
        Self {
            name: "BPIC WIB station".to_string(),
            poll_interval_ms: 1_000,
            probe_timeout_ms: 500,
        }
    }
}

/// One `[[mcu]]` entry: one link the PC owns — on this station the WIB on
/// COM3 (the TIBs behind it are not PC ports and get no entries). The link
/// is reached over `transport`: a serial COM port (default) or a LAN/IP
/// endpoint (`tcp`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McuEntry {
    /// Display name, e.g. `WIB` (falls back to the endpoint if empty).
    #[serde(default)]
    pub label: String,
    /// Serial port name; a bare `COM3` is auto-prefixed to `\\.\COM3`.
    /// Empty for `transport = "tcp"` entries (there is no COM port).
    #[serde(default)]
    pub port: String,
    /// How the link is reached: `"serial"` (a COM port on this PC) or
    /// `"tcp"` (a LAN/IP endpoint — `ip:port`). Anything else is refused at
    /// load: unknown vocabulary is an error, never a guess.
    #[serde(default = "default_transport")]
    pub transport: String,
    /// `ip:port` endpoint; required when `transport = "tcp"`, ignored for
    /// serial. The vendor's own addressing scheme is the same shape
    /// (`ZmqDevice.lua:75` documents `"127.0.0.1:7601"` for its tcp type).
    #[serde(default)]
    pub address: String,
    /// Baud rate (230400 is the verified fixture rate). Ignored for tcp.
    #[serde(default = "default_baud")]
    pub baud: u32,
    /// Read-only probe command; the reply must contain `_done`.
    /// `tt_*` commands are LF-terminated per the CYG contract.
    #[serde(default = "default_probe_cmd")]
    pub probe_cmd: String,
}

fn default_baud() -> u32 {
    230_400
}

fn default_transport() -> String {
    "serial".to_string()
}

fn default_probe_cmd() -> String {
    "tt_info".to_string()
}

impl McuEntry {
    /// Label for display; empty labels fall back to the endpoint.
    pub fn display_label(&self) -> String {
        if self.label.is_empty() {
            self.link_ref()
        } else {
            self.label.clone()
        }
    }

    /// The endpoint as the operator knows it: `COM3` for serial,
    /// `tcp://192.168.1.10:7000` for LAN. What the MCU pane and the run
    /// report show as "the link".
    pub fn link_ref(&self) -> String {
        match self.transport.as_str() {
            "tcp" => format!("tcp://{}", self.address),
            _ => self.port.clone(),
        }
    }

    /// Endpoint plus the settings that matter for it, for the run report:
    /// `COM3 @ 230400` for serial, `tcp://ip:port` for LAN (baud is a serial
    /// concept; a socket has none).
    pub fn link_summary(&self) -> String {
        match self.transport.as_str() {
            "tcp" => self.link_ref(),
            _ => format!("{} @ {}", self.port, self.baud),
        }
    }

    /// Validate one entry. `load` runs this over the whole file so a broken
    /// endpoint is an error at load time — the console says why, and no run
    /// ever inherits a half-typed transport.
    pub fn validate(&self, index: usize) -> Result<(), String> {
        let where_ = format!("mcu entry #{} ({})", index + 1, self.display_label());
        match self.transport.as_str() {
            "serial" => {
                if self.port.is_empty() {
                    return Err(format!(
                        "{where_}: transport 'serial' needs a port (e.g. COM3)"
                    ));
                }
            }
            "tcp" => {
                if self.address.is_empty() {
                    return Err(format!(
                        "{where_}: transport 'tcp' needs an address (ip:port)"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "{where_}: unknown transport '{other}' (supported: serial, tcp)"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceConfig {
    #[serde(default)]
    pub device: DeviceSec,
    /// The MCU list — its length is the configured MCU count.
    #[serde(default)]
    pub mcu: Vec<McuEntry>,
}

impl DeviceConfig {
    pub fn count(&self) -> usize {
        self.mcu.len()
    }
}

/// Sample written next to the exe on first run. Mirrors the verified WIB
/// setup (COM3 @ 230400) and states the station wiring, so the sample can
/// never be misread as "one port per TIB".
pub const SAMPLE_CONFIG: &str = r#"# bpic station console — MCU device configuration.
#
# Station wiring: software -> PC -> COM3 -> one WIB -> many TIBs.
# The WIB on COM3 is the PC's ONE serial link. The TIBs sit behind the WIB
# and are NOT PC serial ports, so they get no [[mcu]] entries here — do not
# add per-TIB ports on guesswork. (The vendor CYG machine wired one USB
# serial per slot instead; its bundle carries no WIB fan-out protocol, so
# TIB addressing through the WIB stays unscripted until verified frames
# exist.)
#
# Number of [[mcu]] entries = number of links the console watches.
# Each entry is ONE link: it is opened over its transport, `<probe_cmd>\n` is
# sent, and the MCU counts as ONLINE when the reply contains '_done' (the CYG
# contract marker). Save this file and the console reloads it automatically.
#
# Transport: "serial" (default — a COM port on this PC) or "tcp" (a LAN/IP
# endpoint, ip:port). The wire bytes are identical either way; the vendor's
# own device layer runs one API over tcp/serial/zmq (ZmqDevice.lua).

[device]
name = "BPIC WIB station"
poll_interval_ms = 1000   # full sweep cadence
probe_timeout_ms = 500    # per-MCU wait for '_done'

# The WIB itself on the PC's COM3 (frame verified 2026-12-11 @ 230400 8N1):
[[mcu]]
label = "WIB"
port  = "COM3"
baud  = 230400
# probe_cmd = "tt_info"   # optional; the default probe command
#
# LAN/IP fixture link — ONLY if this station actually has one (confirmed with
# whoever wired the fixture; never invent an endpoint). It replaces `port`
# and `baud`:
# [[mcu]]
# label = "WIB-LAN"
# transport = "tcp"
# address = "192.168.1.10:7000"   # ip:port of the fixture endpoint
"#;

/// Parse the config file. Errors are strings meant for the console status.
///
/// Beyond TOML syntax, every entry is validated (transport vocabulary,
/// required endpoint fields): a half-typed config must fail loudly at load,
/// not silently mis-probe a run.
pub fn load(path: &Path) -> Result<DeviceConfig, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let cfg: DeviceConfig =
        toml::from_str(&text).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    for (i, entry) in cfg.mcu.iter().enumerate() {
        entry.validate(i)?;
    }
    Ok(cfg)
}

/// Load the config, creating the sample file when it does not exist yet.
/// Returns the parsed config (empty on error) plus a banner message.
pub fn load_or_create_sample(path: &Path) -> (DeviceConfig, Option<String>) {
    if !path.exists() {
        return match fs::write(path, SAMPLE_CONFIG) {
            Ok(()) => (
                DeviceConfig::default(),
                Some(format!(
                    "created sample config {} — edit it to list your MCUs",
                    path.display()
                )),
            ),
            Err(e) => (
                DeviceConfig::default(),
                Some(format!(
                    "cannot write sample config {}: {e}",
                    path.display()
                )),
            ),
        };
    }
    match load(path) {
        Ok(cfg) => (cfg, None),
        Err(e) => (DeviceConfig::default(), Some(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_config_parses_with_defaults() {
        let cfg: DeviceConfig = toml::from_str(SAMPLE_CONFIG).expect("sample must parse");
        assert_eq!(cfg.count(), 1, "sample ships the verified WIB on COM3");
        let m = &cfg.mcu[0];
        assert_eq!(m.label, "WIB");
        assert_eq!(m.port, "COM3");
        assert_eq!(m.baud, 230_400);
        assert_eq!(m.probe_cmd, "tt_info");
        assert_eq!(cfg.device.poll_interval_ms, 1_000);
        assert_eq!(cfg.device.probe_timeout_ms, 500);
    }

    #[test]
    fn entry_count_is_the_link_count_and_defaults_fill_in() {
        // Neutral labels on purpose: on this station the only PC-owned link
        // is the WIB on COM3 (the TIBs behind it are not PC ports), so the
        // multi-entry mechanic is tested with names that cannot be misread
        // as "one port per TIB".
        let text = r#"
[[mcu]]
label = "LINK-A"
port = "COM4"

[[mcu]]
label = "LINK-B"
port = "COM5"
baud = 115200
"#;
        let cfg: DeviceConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.count(), 2);
        assert_eq!(
            cfg.mcu[0].baud, 230_400,
            "baud defaults to the fixture rate"
        );
        assert_eq!(cfg.mcu[1].baud, 115_200);
        assert_eq!(cfg.mcu[1].probe_cmd, "tt_info");
        assert_eq!(
            cfg.device.name, "BPIC WIB station",
            "[device] defaults apply"
        );
    }

    #[test]
    fn empty_label_falls_back_to_port() {
        let cfg: DeviceConfig = toml::from_str("[[mcu]]\nport = \"COM9\"\n").unwrap();
        assert_eq!(cfg.mcu[0].display_label(), "COM9");
    }

    #[test]
    fn transport_defaults_to_serial_and_tcp_entries_parse() {
        let cfg: DeviceConfig = toml::from_str(
            r#"
[[mcu]]
label = "WIB"
port = "COM3"

[[mcu]]
label = "WIB-LAN"
transport = "tcp"
address = "192.168.1.10:7000"
"#,
        )
        .unwrap();
        assert_eq!(cfg.mcu[0].transport, "serial", "old configs stay serial");
        assert_eq!(cfg.mcu[0].link_ref(), "COM3");
        assert_eq!(cfg.mcu[0].link_summary(), "COM3 @ 230400");
        assert_eq!(cfg.mcu[1].transport, "tcp");
        assert_eq!(cfg.mcu[1].link_ref(), "tcp://192.168.1.10:7000");
        assert_eq!(cfg.mcu[1].link_summary(), "tcp://192.168.1.10:7000");
        assert!(cfg.mcu[1].port.is_empty(), "a tcp entry has no COM port");
    }

    #[test]
    fn load_refuses_unknown_transport_and_missing_endpoints() {
        let dir = std::env::temp_dir().join("bpic_mcu_cfg_test_transport");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Unknown vocabulary is an error, never a guess.
        let path = dir.join("bad_transport.toml");
        fs::write(
            &path,
            "[[mcu]]\nlabel = \"X\"\ntransport = \"zeromq\"\nport = \"COM3\"\n",
        )
        .unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.contains("unknown transport 'zeromq'"), "got: {err}");
        assert!(err.contains("supported: serial, tcp"), "got: {err}");

        // tcp without an address cannot be opened — refuse at load.
        let path = dir.join("tcp_no_address.toml");
        fs::write(&path, "[[mcu]]\nlabel = \"X\"\ntransport = \"tcp\"\n")
        .unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.contains("needs an address"), "got: {err}");

        // serial without a port — same story.
        let path = dir.join("serial_no_port.toml");
        fs::write(&path, "[[mcu]]\nlabel = \"X\"\nport = \"\"\n").unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.contains("needs a port"), "got: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_toml_is_a_string_error_not_a_panic() {
        let dir = std::env::temp_dir().join("bpic_mcu_cfg_test_invalid");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.toml");
        fs::write(&path, "this is not = = toml").unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.contains("invalid TOML"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_creates_the_sample() {
        let dir = std::env::temp_dir().join("bpic_mcu_cfg_test_missing");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcu_devices.toml");
        let (cfg, banner) = load_or_create_sample(&path);
        assert_eq!(cfg.count(), 0, "sample not loaded into this run yet");
        assert!(banner.unwrap().contains("created sample config"));
        assert!(path.exists(), "sample file written");
        // second call loads what was written
        let (cfg2, banner2) = load_or_create_sample(&path);
        assert_eq!(cfg2.count(), 1);
        assert!(banner2.is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}