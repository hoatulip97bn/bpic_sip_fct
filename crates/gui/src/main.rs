//! `bpic-gui` — run-the-exe monitor for the WIB/TIB fixture: a native Win32
//! window listing every configured MCU with a live ONLINE/OFFLINE indicator.
//!
//! How an MCU is judged online (the fixture contract, not guesswork): each
//! TIB/site has its own serial link; the link is opened, `<probe_cmd>\n` is
//! sent (CYG contract: `tt_*` commands are LF-terminated), and the MCU is
//! ONLINE when the reply contains the `_done` marker — the same detect string
//! the firmware and the Trantest/CYG drivers use. `tt_brddetect` is *not*
//! used for presence: per firmware analysis it answers "DUT seated?" (0/1),
//! not board inventory.
//!
//! The device list lives in `mcu_devices.toml` next to the exe (auto-created
//! sample on first run; one `[[mcu]]` entry = one MCU). Saving an edit
//! hot-reloads the window — no restart. No GUI crate: `user32`/`gdi32` via
//! inline FFI, same dependency-free philosophy as `hal::windows`.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
#[cfg(windows)]
mod poll;
#[cfg(windows)]
mod win;

fn main() {
    #[cfg(not(windows))]
    {
        eprintln!("bpic-gui is a Windows-only Win32 monitor; run it on Windows.");
        std::process::exit(1);
    }
    #[cfg(windows)]
    windows_main();
}

/// Milestone log (%TEMP%\bpic_gui.log): start, window creation and message
/// loop exit — cheap diagnostics for headless/remote launches.
#[cfg(windows)]
pub(crate) fn log(line: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("bpic_gui.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "{ms} {line}");
    }
}

#[cfg(windows)]
fn windows_main() {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    // Config: first CLI argument, else next to the exe.
    let cfg_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let mut p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bpic-gui.exe"));
            p.pop();
            p.push("mcu_devices.toml");
            p
        });
    let (cfg, notice) = config::load_or_create_sample(&cfg_path);
    crate::log(&format!(
        "start: {} mcu(s), notice={:?}",
        cfg.count(),
        notice
    ));

    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Mutex::new(cfg));

    // Poller thread: sweeps the list, ships snapshots to the UI thread.
    let worker_cfg = Arc::clone(&shared);
    let worker_stop = Arc::clone(&stop);
    let worker = std::thread::spawn(move || poll::poll_loop(worker_cfg, tx, worker_stop));

    let code = win::run(win::Launch {
        cfg: shared,
        cfg_path,
        notice,
        rx,
        stop,
    });
    // WM_DESTROY already set the stop flag; the poller finishes its current
    // sweep (bounded by probe_timeout_ms per MCU) and exits.
    let _ = worker.join();
    std::process::exit(code);
}
