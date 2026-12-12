//! Per-MCU liveness polling for the station console's MCU pane.
//!
//! One sweep = walk the configured MCU list; for each entry open its link —
//! a serial COM port or a LAN/IP endpoint, per the entry's `transport` field
//! (audit F6: the wire contract is transport-agnostic, `ZmqDevice.lua:31-35`
//! runs one device API over tcp/serial/zmq) — send `<probe_cmd>\n` (CYG
//! contract: `tt_*` commands are LF-terminated, LuaDriver `SendCmd`), and
//! watch the reply for the `_done` marker — the same detect string the
//! firmware and Trantest scripts use (`SendDetectString = '_done\r\n'`,
//! `Board_Detect.xml` step `tt_brddetect`).
//!
//! A fresh `CreateFile` per sweep means an empty driver queue, so there is no
//! stale-response hazard (unlike a long-lived channel, which needs a purge).
//! The opener is injected so the whole sweep is testable without hardware.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bpic_domain::Result as DomainResult;
use bpic_hal::windows::{UartConfig, WinUartPort};
use bpic_hal::UartPort;

use super::config::{DeviceConfig, McuEntry};

/// Liveness verdict for one MCU link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Port opened and the reply contained `_done`.
    Online,
    /// Port opened but no `_done` within the timeout (MCU silent/dead).
    Offline,
    /// The port itself could not be used (busy, missing, I/O error).
    LinkError,
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            State::Online => "ONLINE",
            State::Offline => "OFFLINE",
            State::LinkError => "LINK ERROR",
        }
    }
}

/// One row of the latest sweep, as handed to the UI thread.
#[derive(Debug, Clone)]
pub struct McuSnapshot {
    pub label: String,
    pub port: String,
    pub state: State,
    /// Evidence line: bytes/ms for ONLINE, reason for the others.
    pub detail: String,
    /// Milliseconds since this MCU was last ONLINE (`None` = never).
    pub age_ms: Option<u128>,
}

/// One completed sweep over the whole configured list.
#[derive(Debug, Clone)]
pub struct Sweep {
    pub rows: Vec<McuSnapshot>,
}

/// Probe one open link: send `cmd\n`, wait for `_done` until `timeout`.
pub fn probe_link(port: &mut dyn UartPort, cmd: &str, timeout: Duration) -> (State, String) {
    let req = format!("{cmd}\n").into_bytes();
    if let Err(e) = port.write_bytes(&req) {
        return (State::LinkError, format!("write failed: {e}"));
    }
    let start = Instant::now();
    let mut acc: Vec<u8> = Vec::new();
    loop {
        match port.read_bytes(8192) {
            Ok(chunk) => {
                if !chunk.is_empty() {
                    acc.extend_from_slice(&chunk);
                    if acc.windows(5).any(|w| w == b"_done") {
                        return (
                            State::Online,
                            format!("{} B in {} ms", acc.len(), start.elapsed().as_millis()),
                        );
                    }
                }
                if start.elapsed() >= timeout {
                    return (
                        State::Offline,
                        format!(
                            "no '_done' in {} ms ({} B seen)",
                            timeout.as_millis(),
                            acc.len()
                        ),
                    );
                }
            }
            Err(e) => return (State::LinkError, format!("read failed: {e}")),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The production opener: a fresh transport per sweep, chosen by the
/// entry's declared `transport` — serial COM (raw Win32; this module only
/// compiles on Windows, per the `mcu/mod.rs` gate) or a LAN/IP endpoint
/// (`TcpLink`, audit F6). An unknown transport is a refusal, never a
/// silent downgrade.
fn open_entry(m: &McuEntry) -> DomainResult<Box<dyn UartPort>> {
    match m.transport.as_str() {
        "tcp" => Ok(Box::new(bpic_hal::tcp::TcpLink::connect(&m.address)?)),
        "serial" => open_serial(m),
        other => Err(format!(
            "unknown transport '{other}' for link '{}'; supported: serial, tcp",
            m.display_label()
        )
        .into()),
    }
}

/// Serial: a fresh raw-Win32 port per sweep (empty driver queue, no stale
/// responses to purge).
fn open_serial(m: &McuEntry) -> DomainResult<Box<dyn UartPort>> {
    let p = WinUartPort::open(&UartConfig {
        port_name: m.port.clone(),
        baud: m.baud,
        ..Default::default()
    })?;
    Ok(Box::new(p))
}

/// Walk the configured MCU list, probing each link in turn.
pub fn sweep(
    cfg: &DeviceConfig,
    last_ok: &mut HashMap<String, Instant>,
    open: impl Fn(&McuEntry) -> DomainResult<Box<dyn UartPort>>,
) -> Vec<McuSnapshot> {
    let mut rows = Vec::with_capacity(cfg.mcu.len());
    for m in &cfg.mcu {
        // Keyed by the endpoint as the operator knows it, so a serial and a
        // tcp entry pointing at the same fixture stay distinct rows.
        let key = format!("{}|{}", m.display_label(), m.link_ref());
        let (state, detail) = match open(m) {
            Err(e) => (State::LinkError, format!("{e}")),
            Ok(mut port) => probe_link(
                &mut *port,
                &m.probe_cmd,
                Duration::from_millis(cfg.device.probe_timeout_ms),
            ),
        };
        if state == State::Online {
            last_ok.insert(key.clone(), Instant::now());
        }
        let age_ms = last_ok.get(&key).map(|t| t.elapsed().as_millis());
        rows.push(McuSnapshot {
            label: m.display_label(),
            port: m.link_ref(),
            state,
            detail,
            age_ms,
        });
    }
    rows
}

/// Background poller: sweep, send the snapshot, sleep, repeat until stopped.
pub fn poll_loop(cfg: Arc<Mutex<DeviceConfig>>, tx: Sender<Sweep>, stop: Arc<AtomicBool>) {
    let mut last_ok: HashMap<String, Instant> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        let (rows, interval) = {
            let guard = cfg.lock().unwrap_or_else(|e| e.into_inner());
            (
                sweep(&guard, &mut last_ok, open_entry),
                guard.device.poll_interval_ms.clamp(200, 60_000),
            )
        };
        if tx.send(Sweep { rows }).is_err() {
            break; // UI gone
        }
        let deadline = Instant::now() + Duration::from_millis(interval);
        while Instant::now() < deadline && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Scripted [`UartPort`]: hands out canned read chunks, then silence.
    struct ScriptedPort {
        chunks: VecDeque<Vec<u8>>,
        fail_write: bool,
    }

    impl ScriptedPort {
        fn new(chunks: Vec<Vec<u8>>) -> Self {
            Self {
                chunks: chunks.into(),
                fail_write: false,
            }
        }
    }

    impl UartPort for ScriptedPort {
        fn write_bytes(&mut self, _bytes: &[u8]) -> DomainResult<()> {
            if self.fail_write {
                return Err("scripted write failure".into());
            }
            Ok(())
        }
        fn read_bytes(&mut self, _max: usize) -> DomainResult<Vec<u8>> {
            Ok(self.chunks.pop_front().unwrap_or_default())
        }
        fn purge_input(&mut self) -> DomainResult<()> {
            // Scripted chunks are deterministic: nothing stale can be queued.
            Ok(())
        }
    }

    fn done_reply() -> Vec<u8> {
        b"tt_info\r\nFW 1.0 fixture_done".to_vec()
    }

    #[test]
    fn probe_marks_done_reply_online() {
        let mut p = ScriptedPort::new(vec![done_reply()]);
        let (state, detail) = probe_link(&mut p, "tt_info", Duration::from_millis(200));
        assert_eq!(state, State::Online);
        assert!(detail.contains("B in"), "detail: {detail}");
    }

    #[test]
    fn probe_accepts_marker_split_across_reads() {
        let mut p = ScriptedPort::new(vec![b"tt_info\r\nbody fixture".to_vec(), b"_done".to_vec()]);
        let (state, _) = probe_link(&mut p, "tt_info", Duration::from_millis(200));
        assert_eq!(state, State::Online);
    }

    #[test]
    fn probe_silence_is_offline_not_an_error() {
        let mut p = ScriptedPort::new(vec![]);
        let (state, detail) = probe_link(&mut p, "tt_info", Duration::from_millis(60));
        assert_eq!(state, State::Offline);
        assert!(detail.contains("no '_done'"), "detail: {detail}");
    }

    #[test]
    fn probe_write_failure_is_link_error() {
        let mut p = ScriptedPort::new(vec![]);
        p.fail_write = true;
        let (state, detail) = probe_link(&mut p, "tt_info", Duration::from_millis(60));
        assert_eq!(state, State::LinkError);
        assert!(detail.contains("write failed"), "detail: {detail}");
    }

    #[test]
    fn sweep_reports_each_entry_and_tracks_last_online_age() {
        let cfg: DeviceConfig = toml::from_str(
            r#"
[device]
probe_timeout_ms = 60

[[mcu]]
label = "WIB"
port = "COM3"

[[mcu]]
label = "LINK-B"
port = "COM4"
"#,
        )
        .unwrap();
        let mut last_ok = HashMap::new();
        let rows = sweep(&cfg, &mut last_ok, |m: &McuEntry| {
            if m.port == "COM3" {
                Ok(Box::new(ScriptedPort::new(vec![done_reply()])) as Box<dyn UartPort>)
            } else {
                Ok(Box::new(ScriptedPort::new(vec![])) as Box<dyn UartPort>)
            }
        });
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].state, State::Online);
        assert_eq!(rows[1].state, State::Offline);
        // The row shows the endpoint as the operator knows it.
        assert_eq!(rows[0].port, "COM3");
        assert!(rows[0].age_ms.is_some(), "online MCU records its age");
        assert!(rows[1].age_ms.is_none(), "never-online MCU has no age");
    }

    #[test]
    fn sweep_open_failure_is_link_error() {
        let cfg: DeviceConfig = toml::from_str("[[mcu]]\nport = \"COM99\"\n").unwrap();
        let mut last_ok = HashMap::new();
        let rows = sweep(&cfg, &mut last_ok, |_| Err("port busy".into()));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, State::LinkError);
        assert!(rows[0].detail.contains("port busy"));
    }

    #[test]
    fn sweep_tcp_entries_show_their_endpoint() {
        // A LAN entry rows up like any other; the opener is injected, so the
        // sweep mechanic is tested without a socket (CI stays hardware-free).
        let cfg: DeviceConfig = toml::from_str(
            r#"
[[mcu]]
label = "WIB-LAN"
transport = "tcp"
address = "192.168.1.10:7000"
"#,
        )
        .unwrap();
        let mut last_ok = HashMap::new();
        let rows = sweep(&cfg, &mut last_ok, |m: &McuEntry| {
            assert_eq!(m.transport, "tcp", "the opener sees the declared transport");
            assert_eq!(m.address, "192.168.1.10:7000");
            Ok(Box::new(ScriptedPort::new(vec![done_reply()])) as Box<dyn UartPort>)
        });
        assert_eq!(rows[0].state, State::Online);
        assert_eq!(rows[0].port, "tcp://192.168.1.10:7000");
        assert_eq!(rows[0].label, "WIB-LAN");
    }
}
