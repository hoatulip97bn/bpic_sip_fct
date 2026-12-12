//! `bpic tui` — the interactive station console (crossterm + ratatui).
//!
//! What this console is: the operator surface over the *same* session, step
//! executor and event rules the CLI and the MCP server drive. Every line it
//! shows is a recorded [`RunEvent`]; nothing is rendered that the journal
//! would not contain. Runs are SIM-only (plan §4): production modes stay
//! unwired until preflight, and this console refuses to pretend otherwise.
//!
//! What it adds over `bpic run`: eight sites driven concurrently, events
//! streamed live through the [`bpic_domain`] tap on the sink, per-site
//! UART/result panes, and the board reset — presentation-level affordances,
//! never new authority.

mod draw;
mod settings;
mod state;
mod theme;

use std::io::Write;
use std::time::Duration;

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseButton,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

use bpic_domain::Result;
use bpic_flow::{compile_yaml, lint, IrRecipe};
use crate::{ModeAvailability, StationMode};

use state::{App, McuRow, Msg, Phase, Session, View};
use crate::users::Role;

/// Options the `tui` subcommand parses; all of them exist on `run` too, so
/// the console cannot be pointed at behaviour the CLI does not have.
pub struct TuiArgs {
    pub profile: String,
    /// None → resolve the bundled identity recipe (see [`resolve_recipe`]).
    pub recipe: Option<std::path::PathBuf>,
    pub scenario: String,
    pub sites: u16,
    pub run_id: String,
    /// Load a finished journal into the console instead of running (read-only).
    pub replay: Option<std::path::PathBuf>,
    /// Where this install keeps its files: run journals under `logs/`, user
    /// recipes under `recipes/`, the MCU config at the top (see [`crate::paths`]).
    pub data_dir: std::path::PathBuf,
}

impl TuiArgs {
    /// The arguments a bare `bpic` gets: the bundled recipe, eight sites,
    /// the happy-path scenario, a fresh run id, the resolved data directory.
    pub fn default_console(data_dir: std::path::PathBuf) -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            profile: "cyg".into(),
            recipe: None,
            scenario: "ok".into(),
            sites: 8,
            run_id: format!("R-TUI-{secs}"),
            replay: None,
            data_dir,
        }
    }
}

/// The recipe compiled into the binary, so a double-clicked `bpic` in a
/// downloaded folder still opens the console.
const EMBEDDED_RECIPE: &str = include_str!("../../../../examples/recipes/fixture_identity.yaml");

/// Where the recipe comes from: the explicit path if given (missing is an
/// error — a typo must not silently fall back), otherwise the first hit of
/// cwd, the data directory's `recipes/` (where a station keeps its test
/// plans), examples/recipes next to cwd and next to the executable, and
/// finally the embedded copy.
fn resolve_recipe(
    requested: Option<&std::path::Path>,
    data_dir: &std::path::Path,
) -> Result<(String, String)> {
    if let Some(p) = requested {
        let src = std::fs::read_to_string(p)?;
        return Ok((src, p.display().to_string()));
    }
    let mut candidates: Vec<std::path::PathBuf> =
        vec!["examples/recipes/fixture_identity.yaml".into()];
    candidates.push(crate::paths::recipes_dir(data_dir).join("fixture_identity.yaml"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("examples/recipes/fixture_identity.yaml"));
            candidates.push(dir.join("fixture_identity.yaml"));
        }
    }
    for c in &candidates {
        if c.is_file() {
            if let Ok(src) = std::fs::read_to_string(c) {
                return Ok((src, c.display().to_string()));
            }
        }
    }
    Ok((
        EMBEDDED_RECIPE.to_string(),
        "(embedded fixture_identity.yaml)".into(),
    ))
}

pub fn run(args: TuiArgs) -> Result<()> {
    // The console comes back ready to test: the last session's mode, pane and
    // recipe are restored from `session.toml` (see `crate::persist` for what
    // is deliberately *not* persisted — sign-in, filter, run history). An
    // explicit --recipe beats the persisted one, always. A broken state file
    // never stops the console: it starts on defaults and says so.
    let (state, state_error) = match crate::persist::ConsoleState::load(&args.data_dir) {
        Ok(s) => (s, None),
        Err(e) => (crate::persist::ConsoleState::default(), Some(e)),
    };
    let requested: Option<std::path::PathBuf> = args.recipe.clone().or_else(|| {
        state
            .last_recipe
            .as_deref()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
    });
    let (src, recipe_desc) = resolve_recipe(requested.as_deref(), &args.data_dir)?;
    let recipes = compile_yaml(&src)?;
    let recipe: IrRecipe = recipes
        .into_iter()
        .next()
        .ok_or_else(|| format!("recipe defines no recipe (source: {recipe_desc})"))?;
    let known: Vec<&str> = crate::R1_CAPABILITIES.to_vec();
    let lint_warnings = lint(&recipe, &known, crate::R1_RULES, crate::R1_FUNCTIONS);

    let scenario = crate::scenario_from(&args.scenario)
        .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;

    let mut app = App::new(&args.profile, args.sites, &args.run_id);
    // The console's run journals and MCU config resolve under the data dir;
    // the recipes folder is created best-effort so a station has an obvious
    // place to drop its test plans (a failure here is not a console failure).
    app.data_dir = args.data_dir.clone();
    let _ = std::fs::create_dir_all(crate::paths::recipes_dir(&args.data_dir));
    // Restore the persisted session context (mode + pane). The persisted mode
    // is re-checked against availability: a mode the console cannot serve
    // never becomes current — a badge would claim a capability the run path
    // does not have. When a mode is served but gated (live runs behind an
    // engineer session), the restore falls back to SIM with a note rather
    // than restoring a mode nobody signed in for.
    let restored_mode = restore_mode(&mut app, &state);
    if let Some(v) = View::ALL.get(state.pane as usize).copied() {
        app.view = v;
    }
    app.scenario = scenario;
    app.scenario_name = args.scenario.clone();
    app.recipe = Some(recipe.clone());
    app.recipe_path = Some(recipe_desc.clone());
    app.lint_warnings = lint_warnings;
    app.status = match (state_error, restored_mode) {
        (Some(e), _) => format!("session state unreadable ({e}) — defaults restored"),
        (None, Some(note)) => format!("{note} | recipe: {recipe_desc} — press r to run (sim)"),
        (None, None) => format!("recipe: {recipe_desc} — press r to run (sim)"),
    };
    start_mcu_monitor(&mut app);

    if let Some(journal) = &args.replay {
        load_journal(&mut app, journal)?;
    }

    let mut terminal = setup_terminal()?;
    // A panic must not leave raw mode, the alternate screen or mouse capture
    // behind: the hook restores them (best effort, through the standard
    // handles — on Windows `win_console::attach` pointed those at the very
    // console we draw into) before the default hook prints the panic where
    // it can still be read.
    install_panic_hook();
    let outcome = event_loop(&mut terminal, &mut app, &recipe);
    // Persist the session on the way out: mode, pane and recipe come back on
    // the next start. Best-effort — a session file that will not write is a
    // lost convenience, never a failed console.
    save_session(&app);
    teardown_terminal(&mut terminal)?;
    outcome
}

/// Restore the terminal on panic, then hand the report to the previous hook.
/// Best effort and idempotent: the normal path tears down explicitly, and a
/// teardown that already ran makes these no-ops.
fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
        );
        prev(info);
    }));
}

// ---------------------------------------------------------------- run driver

fn start_run(app: &mut App, recipe: &IrRecipe) {
    if app.running() {
        app.status = String::from("a run is already in flight");
        return;
    }
    app.reset();
    for s in &mut app.sites {
        s.phase = Phase::Running;
    }
    app.finished_sites = 0;
    app.journal_written = false;
    app.status = format!(
        "running scenario '{}' on {} sites…",
        app.scenario_name, app.total_sites
    );

    // One worker per site, staggered like real insertions. Each worker runs
    // the identical session the headless CLI runs; the only difference is the
    // event tap, which mirrors recorded events to the console as they happen.
    // The tap carries bare RunEvents (the session's contract); a relay folds
    // them into the console's Msg stream so one receiver serves both.
    let (etx, erx) = std::sync::mpsc::channel();
    let ctx = app.tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = erx.recv() {
            if ctx.send(Msg::Ev(e)).is_err() {
                break;
            }
        }
    });

    // A fresh cancellation token per run: `A` sets it, and every site worker's
    // step gate observes it at the next step boundary. Stored on the console so
    // the key handler can reach it; cloned into each worker so they share one
    // flag — one `A` stops the whole run, cleanly, between steps.
    let abort_token = crate::step::AbortToken::default();
    app.abort_token = abort_token.clone();

    for (i, site_state) in app.sites.iter().enumerate() {
        let site = site_state.site;
        let recipe = recipe.clone();
        let scenario = app.scenario;
        let run_id = app.run_id.clone();
        let tx = app.tx.clone();
        let etx_i = etx.clone();
        let abort_i = abort_token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120 * i as u64));
            let attempt = format!("A{site:02}");
            let outcome = crate::session::run_recipe_live(
                &recipe,
                scenario,
                Some("SIM-FIX-0001"),
                &run_id,
                &attempt,
                site,
                etx_i,
                &abort_i,
            );
            match outcome {
                Ok((_, final_state)) => {
                    let _ = tx.send(Msg::SiteDone {
                        site,
                        final_state: format!("{final_state:?}"),
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::SiteErr {
                        site,
                        err: e.to_string(),
                    });
                }
            }
        });
    }
}

/// Fold streamed events into the console and keep the run bookkeeping honest.
/// Returns whether anything visible changed — the loop draws only then.
fn drain(app: &mut App) -> bool {
    let mut changed = false;
    loop {
        let Some(rx) = app.rx.as_ref() else { return changed };
        match rx.try_recv() {
            Ok(Msg::Ev(e)) => {
                if let Some(s) = app.sites.iter_mut().find(|s| s.site == e.site) {
                    s.absorb(&e);
                }
                changed = true;
            }
            Ok(Msg::SiteDone { site, final_state }) => {
                if let Some(s) = app.sites.iter_mut().find(|s| s.site == site) {
                    s.refresh_summary();
                    if s.phase != Phase::Fault {
                        s.state_text = final_state;
                    }
                }
                app.finished_sites += 1;
                changed = true;
            }
            Ok(Msg::SiteErr { site, err }) => {
                if let Some(s) = app.sites.iter_mut().find(|s| s.site == site) {
                    s.phase = Phase::Fault;
                    s.reason = Some(err);
                    s.refresh_summary();
                }
                app.finished_sites += 1;
                changed = true;
            }
            Ok(Msg::Mcu(rows)) => {
                app.mcu_rows = rows;
                changed = true;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // Every worker went away; nothing more will stream.
                break;
            }
        }
    }
    // The run is over when every worker reported — and only then. A run that
    // is still in flight has no journal yet: partial journals invite replaying
    // half a fact as if it were whole.
    if app.finished_sites > 0 && app.finished_sites >= app.total_sites && !app.journal_written {
        app.journal_written = true;
        changed = true;
        let (pass, ran) = app.yield_stats();
        app.status = format!("run complete — {pass}/{ran} sites passed");
        // Persist what the console showed: the buffered journal is the sim
        // contract (G2) — the same allowance `bpic run --buffered` makes.
        if let Err(e) = write_journal(app) {
            app.status = format!("run complete, but journal write failed: {e}");
        }
    }
    if check_mcu_reload(app) {
        changed = true;
    }
    changed
}

// ------------------------------------------------------------------ MCU links

/// Where the MCU device config lives: the data directory first (the
/// canonical home of an install — one folder, and not a program directory
/// that may be read-only), then next to the exe (a deployed station PC that
/// already has one there), then the working directory. If none exists the
/// console writes the sample into the data directory so there is something
/// to edit.
fn locate_mcu_config(data_dir: &std::path::Path) -> std::path::PathBuf {
    let dd_path = data_dir.join("mcu_devices.toml");
    if dd_path.exists() {
        return dd_path;
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("mcu_devices.toml")));
    if let Some(p) = &exe_dir {
        if p.exists() {
            return p.clone();
        }
    }
    let cwd = std::path::Path::new("mcu_devices.toml").to_path_buf();
    if cwd.exists() {
        return cwd;
    }
    dd_path
}

/// Start the MCU liveness monitor: the console's own `mcu` module is the one
/// definition of ONLINE for the whole station (the former standalone
/// `bpic-gui` window was removed; its probe and config live on here). On
/// Windows a background thread sweeps every link over its serial port;
/// elsewhere the pane still lists the configured MCUs, honestly labelled
/// NOT PROBED (this OS has no serial stack for them).
fn start_mcu_monitor(app: &mut App) {
    let path = locate_mcu_config(&app.data_dir);
    app.mcu_cfg_path = path.clone();
    let (cfg, notice) = crate::mcu::config::load_or_create_sample(&path);
    app.mcu_cfg_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    app.tib_count = cfg.device.tib_count;

    let base_note = match notice {
        Some(n) => n,
        None if cfg.mcu.is_empty() => {
            String::from("no [[mcu]] entries — edit the config to add WIB/TIB links")
        }
        None => format!(
            "probing every {} ms — saving the config hot-reloads",
            cfg.device.poll_interval_ms.clamp(200, 60_000)
        ),
    };

    #[cfg(windows)]
    {
        let shared = std::sync::Arc::new(std::sync::Mutex::new(cfg));
        let (tx, rx) = std::sync::mpsc::channel::<crate::mcu::poll::Sweep>();
        // Bridge: sweep verdicts -> console messages. When the console is
        // gone its receiver drops and the poller exits on its next send —
        // no stop flag to thread through the view model.
        let ctx = app.tx.clone();
        std::thread::spawn(move || {
            for sweep in rx {
                let rows: Vec<McuRow> = sweep.rows.iter().map(snapshot_row).collect();
                if ctx.send(Msg::Mcu(rows)).is_err() {
                    break;
                }
            }
        });
        let worker_cfg = std::sync::Arc::clone(&shared);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        std::thread::spawn(move || crate::mcu::poll::poll_loop(worker_cfg, tx, stop));
        app.mcu_shared = Some(shared);
        app.mcu_note = base_note;
    }
    #[cfg(not(windows))]
    {
        app.mcu_rows = config_rows(&cfg);
        app.mcu_note = format!(
            "{base_note} — serial probing runs on the Windows station PC; this pane lists the config here"
        );
    }
}

#[cfg(windows)]
fn snapshot_row(s: &crate::mcu::poll::McuSnapshot) -> McuRow {
    McuRow {
        label: s.label.clone(),
        port: s.port.clone(),
        state: s.state.label().to_string(),
        detail: s.detail.clone(),
        age_ms: s.age_ms,
    }
}

/// Configured-but-not-probed rows: the fallback when no poller thread is
/// running (non-Windows, or a platform without serial probing). The pane
/// says so in words rather than pretending a verdict.
fn config_rows(cfg: &crate::mcu::config::DeviceConfig) -> Vec<McuRow> {
    cfg.mcu
        .iter()
        .map(|m| McuRow {
            label: m.display_label(),
            port: m.port.clone(),
            state: String::from("NOT PROBED"),
            detail: String::from("serial probing is Windows-only; edit + save to reload"),
            age_ms: None,
        })
        .collect()
}

/// Hot-reload the device config when the file changed on disk — the same
/// contract the standalone monitor keeps: save the edit, no restart.
/// Returns whether the reload changed anything visible.
fn check_mcu_reload(app: &mut App) -> bool {
    let Ok(mtime) = std::fs::metadata(&app.mcu_cfg_path).and_then(|m| m.modified()) else {
        return false;
    };
    if app.mcu_cfg_mtime == Some(mtime) {
        return false;
    }
    app.mcu_cfg_mtime = Some(mtime);
    match crate::mcu::config::load(&app.mcu_cfg_path) {
        Ok(cfg) => {
            app.tib_count = cfg.device.tib_count;
            if let Some(shared) = &app.mcu_shared {
                if let Ok(mut guard) = shared.lock() {
                    *guard = cfg.clone();
                }
            } else {
                app.mcu_rows = config_rows(&cfg);
            }
            app.mcu_note = format!("config reloaded: {} MCU(s)", cfg.mcu.len());
        }
        Err(e) => app.mcu_note = format!("config reload failed: {e}"),
    }
    true
}

fn write_journal(app: &mut App) -> Result<()> {
    use bpic_station_io::Journal;
    // Run journals land in the install's logs directory, not in whatever
    // working directory the console happened to be launched from.
    crate::paths::ensure_logs_dir(&app.data_dir)?;
    let path = crate::paths::tui_journal(&app.data_dir, &app.run_id);
    let journal = Journal::open_buffered(&path)?;
    for e in app.all_events() {
        journal.append(e)?;
    }
    app.status = format!("run complete — journal: {}", path.display());
    Ok(())
}

/// Load a finished journal into the console (read-only view; no run possible
/// from replayed events — the console says so in the status line).
fn load_journal(app: &mut App, path: &std::path::Path) -> Result<()> {
    let events = bpic_station_io::Journal::open_buffered(path)?.replay()?;
    for e in &events {
        if let Some(s) = app.sites.iter_mut().find(|s| s.site == e.site) {
            s.absorb(e);
        }
    }
    for s in app.sites.iter_mut() {
        s.refresh_summary();
        if !s.events.is_empty() {
            s.phase = if s.reason.is_some() {
                Phase::Fault
            } else {
                Phase::Done
            };
        }
    }
    app.run_id = events
        .first()
        .map(|e| e.run_id.clone())
        .unwrap_or_else(|| "(unknown)".into());
    app.journal_path = Some(path.to_path_buf());
    app.status = format!("replaying {} — read-only", path.display());
    Ok(())
}

// ---------------------------------------------------------------- event loop

// ---------------------------------------------------------------- terminal

/// The console writes through a boxed writer, not `std::io::stdout` directly:
/// on Windows a double-clicked exe gets a freshly allocated console whose
/// handles std never sees, and only an explicit CONOUT$ file reaches it.
#[cfg(windows)]
mod win_console {
    use std::io::Write;

    // Dependency-free Win32 FFI — the crate's standing philosophy.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> isize;
        fn AllocConsole() -> i32;
        fn SetStdHandle(nStdHandle: i32, hConsoleHandle: isize) -> i32;
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const std::ffi::c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: isize,
        ) -> isize;
        fn SetConsoleOutputCP(wCodePageID: u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hWnd: isize, lpText: *const u16, lpCaption: *const u16, uType: u32) -> i32;
    }

    const STD_INPUT_HANDLE: i32 = -10;
    const STD_OUTPUT_HANDLE: i32 = -11;
    const STD_ERROR_HANDLE: i32 = -12;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const OPEN_EXISTING: u32 = 3;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_con(name: &str) -> Option<std::fs::File> {
        use std::os::windows::io::FromRawHandle;
        let path = wide(name);
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                0,
            )
        };
        if h == -1 || h == 0 {
            return None;
        }
        // -1/-2 are INVALID_HANDLE_VALUE/-1 sentinel values, not handles.
        if h <= 0 || (h == isize::MAX) {
            return None;
        }
        Some(unsafe { std::fs::File::from_raw_handle(h as _) })
    }

    /// If the process has no console (double-clicked exe), allocate one and
    /// point the standard handles at it so crossterm's input source finds a
    /// keyboard. Returns the CONOUT$ file the console should draw to.
    pub fn attach() -> Option<Box<dyn Write>> {
        let had = unsafe { GetConsoleWindow() != 0 };
        if !had && unsafe { AllocConsole() } == 0 {
            return None;
        }
        if !had {
            unsafe {
                SetConsoleOutputCP(65001); // UTF-8: the UI draws box characters
            }
            if let Some(f) = open_con("CONIN$") {
                let h = std::os::windows::io::AsRawHandle::as_raw_handle(&f);
                unsafe {
                    SetStdHandle(STD_INPUT_HANDLE, h as isize);
                }
                std::mem::forget(f); // the console owns this handle now
            }
            for (name, which) in [
                ("CONOUT$", STD_OUTPUT_HANDLE),
                ("CONOUT$", STD_ERROR_HANDLE),
            ] {
                if let Some(f) = open_con(name) {
                    let h = std::os::windows::io::AsRawHandle::as_raw_handle(&f);
                    unsafe {
                        SetStdHandle(which, h as isize);
                    }
                    std::mem::forget(f);
                }
            }
        }
        open_con("CONOUT$").map(|f| Box::new(f) as Box<dyn Write>)
    }

    /// Last-resort error surface for a double-clicked exe: std streams go
    /// nowhere, so the message lands in a log file and a message box.
    pub fn fatal(msg: &str) {
        let path = std::env::temp_dir().join("bpic_tui.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{msg}");
        }
        let text = wide(msg);
        let caption = wide("bpic");
        unsafe {
            MessageBoxW(
                0,
                text.as_ptr(),
                caption.as_ptr(),
                0x10, /* MB_ICONERROR */
            );
        }
    }
}

#[cfg(not(windows))]
mod win_console {
    pub fn attach() -> Option<Box<dyn std::io::Write>> {
        None
    }
    pub fn fatal(_msg: &str) {}
}

fn setup_terminal() -> std::io::Result<Terminal<CrosstermBackend<Box<dyn Write>>>> {
    // On Windows with no console, allocate one *before* crossterm initialises,
    // so its input source binds to the new console's keyboard.
    let writer = win_console::attach().unwrap_or_else(|| Box::new(std::io::stdout()));
    enable_raw_mode()?;
    let mut w = writer;
    execute!(w, EnterAlternateScreen, EnableMouseCapture)?;
    w.flush()?;
    Terminal::new(CrosstermBackend::new(w))
}

fn teardown_terminal(
    terminal: &mut Terminal<CrosstermBackend<Box<dyn Write>>>,
) -> std::io::Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Box<dyn Write>>>,
    app: &mut App,
    recipe: &IrRecipe,
) -> Result<()> {
    loop {
        if drain(app) {
            app.dirty = true;
        }
        // Draw only when something changed — input, streamed data, resize.
        // An idle console does not rebuild frames on an unconditional tick.
        if app.dirty {
            terminal.draw(|f| draw::frame(app, f)).map_err(io_err)?;
            app.dirty = false;
        }

        // A short poll keeps the UI responsive while events stream in.
        if !event::poll(Duration::from_millis(50)).map_err(io_err)? {
            continue;
        }
        match event::read().map_err(io_err)? {
            Event::Mouse(m) => {
                // Help modal, detail overlay, and health/trace/settings
                // overlays trap focus: a click must not land on the panes
                // hidden behind them.
                if app.help
                    || app.detail_open
                    || app.health_open
                    || app.trace_open
                    || app.settings.is_some()
                {
                    continue;
                }
                use crossterm::event::MouseEventKind;
                match m.kind {
                    // A click only counts where the last frame actually drew
                    // something — stale rects are cleared every frame.
                    MouseEventKind::Down(MouseButton::Left) => {
                        let (col, row) = (m.column, m.row);
                        if row == app.hit.tabs_y {
                            for (x0, x1, v) in &app.hit.tabs {
                                if *x0 <= col && col < *x1 {
                                    app.view = *v;
                                    app.scroll = 0;
                                }
                            }
                        }
                        for (y, idx) in &app.hit.site_rows {
                            if *y == row {
                                app.selected = *idx;
                            }
                        }
                    }
                    MouseEventKind::ScrollUp => match app.view {
                        View::Dashboard => app.move_selection(-1),
                        _ => app.scroll = app.scroll.saturating_sub(3),
                    },
                    MouseEventKind::ScrollDown => match app.view {
                        View::Dashboard => app.move_selection(1),
                        _ => app.scroll = app.scroll.saturating_add(3),
                    },
                    _ => {}
                }
                app.dirty = true;
            }
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                // Vim is the keymap: h/l move across panes, j/k through rows
                // and lines, gg/G to the ends, d/u half-pages, v/Esc visual
                // mode. Any key *except* `g` cancels a pending `g`, exactly
                // like vim resolving an incomplete mapping — clearing on `g`
                // too would make `gg` impossible to ever complete.
                if key.code != KeyCode::Char('g') {
                    app.pending_g = false;
                }
                app.dirty = true;

                // Filter mode (`/`): every key is filter text, including `q`
                // and Esc — a filter being typed is never a command. Enter
                // commits, Esc clears, Backspace deletes. Display-only: this
                // never changes data or machine state.
                if app.filtering {
                    match key.code {
                        KeyCode::Esc => {
                            app.filtering = false;
                            app.filter.clear();
                            app.status = String::from("filter cleared");
                        }
                        KeyCode::Enter => {
                            app.filtering = false;
                            let vis = app.visible_sites();
                            // Keep the selection on a row the filter left visible.
                            if !vis.is_empty() && !vis.contains(&app.selected) {
                                app.selected = vis[0];
                            }
                            app.status = if app.filter.is_empty() {
                                String::from("filter cleared")
                            } else {
                                format!("filter '{}' — {} site(s) shown", app.filter, vis.len())
                            };
                        }
                        KeyCode::Backspace => {
                            app.filter.pop();
                        }
                        KeyCode::Char(c) => app.filter.push(c),
                        _ => {}
                    }
                    continue;
                }

                // Sign-in overlay (`L`): every key is entry text — Tab moves
                // between name and password, Enter advances (then signs in),
                // Backspace deletes, Esc cancels. A typed password is never a
                // command, exactly like the filter.
                if app.login_open {
                    match key.code {
                        KeyCode::Esc => {
                            app.login_open = false;
                            app.login_name.clear();
                            app.login_pw.clear();
                            app.login_error = None;
                        }
                        KeyCode::Tab => app.login_pw_focus = !app.login_pw_focus,
                        KeyCode::Enter => {
                            if app.login_pw_focus {
                                try_sign_in(app);
                            } else {
                                app.login_pw_focus = true;
                            }
                        }
                        KeyCode::Backspace => {
                            if app.login_pw_focus {
                                app.login_pw.pop();
                            } else {
                                app.login_name.pop();
                            }
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if app.login_pw_focus {
                                app.login_pw.push(c);
                            } else {
                                app.login_name.push(c);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // The mode picker traps focus: j/k move the candidate, Enter
                // applies it (an unservable mode is refused with its reason),
                // M/Esc close it. Navigation must not run behind an open modal.
                if app.mode_open {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('M') => app.mode_open = false,
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.mode_selected = (app.mode_selected + 1) % StationMode::ALL.len()
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.mode_selected = if app.mode_selected == 0 {
                                StationMode::ALL.len() - 1
                            } else {
                                app.mode_selected - 1
                            }
                        }
                        KeyCode::Enter => select_mode(app),
                        _ => {}
                    }
                    continue;
                }

                // Health/trace overlays trap focus: scroll keys navigate the
                // overlay, Esc/F2/F3 close it, everything else is swallowed so
                // navigation cannot run behind it.
                if app.health_open || app.trace_open {
                    match key.code {
                        KeyCode::Esc | KeyCode::F(2) | KeyCode::F(3) => {
                            app.health_open = false;
                            app.trace_open = false;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.scroll = app.scroll.saturating_add(1)
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.scroll = app.scroll.saturating_sub(1)
                        }
                        KeyCode::Char('d') => app.scroll = app.scroll.saturating_add(10),
                        KeyCode::Char('u') => app.scroll = app.scroll.saturating_sub(10),
                        KeyCode::Char('g') => {
                            if app.pending_g {
                                app.scroll = 0;
                            } else {
                                app.pending_g = true;
                            }
                        }
                        KeyCode::Char('G') => app.scroll = u16::MAX,
                        KeyCode::Char('f') => app.follow = !app.follow,
                        _ => {}
                    }
                    continue;
                }

                // The settings overlay traps focus: its keys move the cursor,
                // edit fields, add/remove links and save; every other key is
                // swallowed so console navigation cannot run behind it.
                if app.settings.is_some() {
                    settings::on_key(app, key);
                    continue;
                }

                // Esc is the UI escape hatch, never "quit": one press takes
                // the innermost step that applies — close help, then the
                // detail overlay, then leave visual mode. `q` remains the
                // only quit.
                if key.code == KeyCode::Esc {
                    if app.help {
                        app.help = false;
                    } else if app.detail_open {
                        app.detail_open = false;
                    } else if app.visual {
                        app.visual = false;
                        app.status = String::from("normal mode");
                    }
                    continue;
                }

                // Quit: q, or Ctrl+C. While a run is in flight the first
                // press only arms — the journal is written when the run
                // finishes, so quitting now would lose it; the second press
                // within the same state confirms.
                if is_quit_key(&key) {
                    if app.running() && !app.quit_armed {
                        app.quit_armed = true;
                        app.status = String::from(
                            "a run is in flight — press q again to quit (the journal would not be written)",
                        );
                    } else {
                        break;
                    }
                    continue;
                }

                // The detail overlay traps focus: Enter closes it, every
                // other key is swallowed so navigation cannot run behind it.
                if app.detail_open {
                    if key.code == KeyCode::Enter {
                        app.detail_open = false;
                    }
                    continue;
                }

                // Visual mode: j/k extend the selection, y yanks it, v
                // returns to normal. Any other key drops out of visual and
                // falls through to the normal keymap (vim would error; a
                // status line is friendlier than a stuck mode).
                if app.visual {
                    match key.code {
                        KeyCode::Char('v') => {
                            app.visual = false;
                            app.status = String::from("normal mode");
                            continue;
                        }
                        KeyCode::Char('y') => {
                            yank(app);
                            continue;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            visual_move(app, 1);
                            continue;
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            visual_move(app, -1);
                            continue;
                        }
                        _ => {
                            app.visual = false;
                            app.status = String::from("visual mode dropped");
                        }
                    }
                }

                match key.code {
                    KeyCode::Char('?') | KeyCode::F(1) => app.help = !app.help,
                    // Station health (F2) and engineering trace (F3) overlays
                    // (Rev5 §4). Opening one closes the others so only a single
                    // modal is ever up.
                    KeyCode::F(2) => {
                        app.health_open = true;
                        app.help = false;
                        app.detail_open = false;
                        app.trace_open = false;
                        app.status = String::from("station health — F2/Esc close");
                    }
                    // The engineering trace is the audit view — engineer
                    // territory. Without a verified engineer sign-in the key
                    // refuses with the reason instead of opening the overlay:
                    // the console presents, and the gate is a refusal, never
                    // a silent downgrade.
                    KeyCode::F(3) => {
                        if app.session.as_ref().map(|s| s.role) == Some(Role::Engineer) {
                            app.trace_open = true;
                            app.help = false;
                            app.detail_open = false;
                            app.health_open = false;
                            app.status =
                                String::from("engineering trace — F3/Esc close, j/k scroll");
                        } else {
                            app.status = String::from(
                                "engineering trace needs an engineer sign-in (L)",
                            );
                        }
                    }
                    // Station settings (F4): the config surface, engineer
                    // territory — `settings::open` refuses with the reason
                    // for anyone else, exactly like the trace above.
                    KeyCode::F(4) => settings::open(app),
                    // `L`: sign in when nobody is signed in, sign out when
                    // somebody is. Both are one keystroke; signing out never
                    // needs confirmation because signing back in is equally
                    // cheap and the session is per-process anyway.
                    KeyCode::Char('L') => {
                        if let Some(s) = app.session.take() {
                            app.status = format!("signed out {}", s.name);
                        } else {
                            app.login_open = true;
                            app.login_name.clear();
                            app.login_pw.clear();
                            app.login_pw_focus = false;
                            app.login_error = None;
                            app.help = false;
                            app.mode_open = false;
                            app.health_open = false;
                            app.trace_open = false;
                            app.detail_open = false;
                            app.status = String::from("sign in — name, Tab, password, Enter");
                        }
                    }
                    // The station mode picker (M): the discoverable answer to
                    // "how do I switch modes?" — it opens with the current
                    // mode's position preselected, so Enter is always safe.
                    KeyCode::Char('M') => {
                        app.mode_open = true;
                        app.help = false;
                        app.detail_open = false;
                        app.health_open = false;
                        app.trace_open = false;
                        app.mode_selected = StationMode::ALL
                            .iter()
                            .position(|m| *m == app.mode)
                            .unwrap_or(0);
                    }
                    // Digits jump straight to a pane — the keyboard form of
                    // the clickable tab strip.
                    KeyCode::Char(c) if ('1'..='6').contains(&c) => {
                        if let Some(v) = View::ALL.get((c as u8 - b'1') as usize) {
                            app.view = *v;
                            app.scroll = 0;
                            app.detail_open = false;
                            save_session(app);
                        }
                    }
                    KeyCode::Char('h')
                    | KeyCode::Char('l')
                    | KeyCode::Char('m')
                    | KeyCode::Left
                    | KeyCode::Right => {
                        app.visual = false; // a selection does not span panes
                        let delta = match key.code {
                            KeyCode::Char('h') | KeyCode::Left => View::ALL.len() - 1,
                            KeyCode::Char('l') | KeyCode::Right => 1,
                            _ => 0,
                        };
                        let i = View::ALL.iter().position(|v| *v == app.view).unwrap_or(0);
                        app.view = if key.code == KeyCode::Char('m') {
                            View::Mcu
                        } else {
                            View::ALL[(i + delta) % View::ALL.len()]
                        };
                        app.scroll = 0;
                        save_session(app);
                    }
                    KeyCode::Char('v') => match draw::pane_lines(app) {
                        Some(lines) if !lines.is_empty() => {
                            app.visual = true;
                            app.anchor = app.scroll as usize;
                            app.cursor = app.scroll as usize;
                            app.status = format!(
                                "visual: {} line(s) — j/k extend, y yank, Esc normal",
                                lines.len()
                            );
                        }
                        _ => {
                            app.status =
                                String::from("visual mode needs a list pane (Events/UART/Result)")
                        }
                    },
                    // Detail-on-drill: when the dashboard's detail pane is
                    // folded away (narrow terminal), Enter opens it.
                    KeyCode::Enter if app.view == View::Dashboard => {
                        let folded = terminal
                            .size()
                            .map(|s| s.width < state::DETAIL_FOLD_WIDTH)
                            .unwrap_or(false);
                        if folded {
                            app.detail_open = true;
                        }
                    }
                    KeyCode::Char('j') | KeyCode::Down => match app.view {
                        View::Dashboard => app.move_selection(1),
                        _ => app.scroll = app.scroll.saturating_add(1),
                    },
                    KeyCode::Char('k') | KeyCode::Up => match app.view {
                        View::Dashboard => app.move_selection(-1),
                        _ => app.scroll = app.scroll.saturating_sub(1),
                    },
                    KeyCode::Char('d') => app.scroll = app.scroll.saturating_add(10),
                    KeyCode::Char('u') => app.scroll = app.scroll.saturating_sub(10),
                    KeyCode::Char('g') => {
                        if app.pending_g {
                            app.scroll = 0;
                        } else {
                            app.pending_g = true;
                        }
                    }
                    KeyCode::Char('G') => app.scroll = u16::MAX,
                    KeyCode::Char('f') => app.follow = !app.follow,
                    KeyCode::Char('r') if !app.running() => {
                        // Inhibit starting a run on a terminal too small to
                        // monitor it: a run you cannot watch is a run you cannot
                        // abort safely, so the console refuses to start one.
                        let size_ok = terminal
                            .size()
                            .map(|s| s.width >= state::MIN_WIDTH && s.height >= state::MIN_HEIGHT)
                            .unwrap_or(true);
                        if size_ok {
                            start_run(app, recipe);
                        } else {
                            app.status = String::from(
                                "terminal too small to monitor a run — enlarge it (min 60x12)",
                            );
                        }
                    }
                    KeyCode::Char('s') if !app.running() => app.cycle_scenario(),
                    KeyCode::Char('x') if !app.running() => app.reset(),
                    // Abort: stop the run in flight. Distinct from quit — the
                    // journal is still written; the run just stops between
                    // steps. Only meaningful while a run is going.
                    KeyCode::Char('A') if app.running() => {
                        app.abort_token.cancel();
                        app.status = String::from(
                            "abort requested — the run stops at the next step boundary",
                        );
                    }
                    // Filter (display-only): narrow the site table to rows
                    // matching what is typed. Never changes data or state.
                    KeyCode::Char('/') if !app.help && !app.detail_open => {
                        app.filtering = true;
                        app.status = String::from(
                            "filter: type to narrow sites — Enter applies, Esc clears",
                        );
                    }
                    _ => {}
                }
            }
            Event::Resize(_, _) => {
                // Layout derives from the frame area every draw; a resize
                // just marks the next frame dirty.
                app.dirty = true;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The quit keys: `q`, and Ctrl+C (raw mode delivers it as a key event).
/// Write the persisted session state (mode, pane, last recipe) atomically.
/// Best-effort by contract: the console never fails because a convenience
/// file would not write.
fn save_session(app: &App) {
    let state = crate::persist::ConsoleState {
        mode: app.mode.tag().to_string(),
        pane: View::ALL
            .iter()
            .position(|v| *v == app.view)
            .unwrap_or(0) as u8,
        last_recipe: app.recipe_path.clone(),
    };
    let _ = state.save(&app.data_dir);
}

/// Verify the typed credentials against `<data-dir>/users.toml` (re-read on
/// every attempt, so an account added while the console runs works without a
/// restart). The password is consumed either way: it lives in memory for the
/// length of one check and nowhere else. A broken store surfaces its parse
/// error — accounts must not silently vanish.
fn try_sign_in(app: &mut App) {
    let name = app.login_name.trim().to_string();
    let pw = std::mem::take(&mut app.login_pw);
    match crate::users::UserStore::load(&app.data_dir) {
        Ok(store) => match store.verify(&name, &pw) {
            Some(role) => {
                app.session = Some(Session {
                    name: name.clone(),
                    role,
                });
                app.login_open = false;
                app.login_name.clear();
                app.login_error = None;
                app.status = format!("signed in {} ({})", name, role.tag());
            }
            None => {
                app.login_error = Some(String::from("wrong username or password"));
            }
        },
        Err(e) => app.login_error = Some(e),
    }
}

/// Apply the highlighted mode. The console serves SIM: every other mode is
/// refused with its reason — a refusal is a message, never a state change —
/// and a switch is never silent: the status line says what happened.
fn select_mode(app: &mut App) {
    let target = StationMode::ALL
        .get(app.mode_selected)
        .copied()
        .unwrap_or(StationMode::Sim);
    app.mode_open = false;
    match target.availability() {
        ModeAvailability::Served => {
            if target == app.mode {
                app.status = format!("already in {} mode", target.badge());
            } else {
                app.mode = target;
                app.status = format!("mode → {}", target.badge());
                // A mode change is worth surviving a crash, not just a clean
                // exit: save now, and again on the way out.
                save_session(app);
            }
        }
        ModeAvailability::Refused(reason) => {
            app.status = format!("{} mode refused: {reason}", target.badge());
        }
    }
}

/// Restore the persisted mode, re-checked against availability: a mode the
/// console cannot serve never becomes current, and the status line says what
/// the restore refused. Returns the note when a persisted mode was refused.
fn restore_mode(app: &mut App, state: &crate::persist::ConsoleState) -> Option<String> {
    let m = crate::StationMode::from_tag(&state.mode)?;
    match m.availability() {
        ModeAvailability::Served => {
            app.mode = m;
            None
        }
        ModeAvailability::Refused(reason) => Some(format!(
            "{} mode refused: {reason} — SIM restored",
            m.badge()
        )),
    }
}

fn is_quit_key(key: &crossterm::event::KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('q'))
        || (key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL))
}

fn io_err(e: std::io::Error) -> bpic_domain::Error {
    Box::new(e)
}

// ------------------------------------------------------------ visual / yank

/// Move the visual cursor by `delta` lines, clamped to the pane, keeping it
/// inside the viewport the way vim keeps the cursor visible.
fn visual_move(app: &mut App, delta: i64) {
    let Some(lines) = draw::pane_lines(app) else {
        return;
    };
    let last = lines.len().saturating_sub(1) as i64;
    let next = (app.cursor as i64 + delta).clamp(0, last) as usize;
    app.cursor = next;
    // Viewport height is unknown to the view model; the terminal is.
    let viewport = crossterm::terminal::size()
        .map(|(_, h)| h.saturating_sub(7) as i64)
        .unwrap_or(20);
    if (next as i64) < app.scroll as i64 {
        app.scroll = next as u16;
    } else if (next as i64) >= app.scroll as i64 + viewport {
        app.scroll = (next as u16).saturating_sub(viewport as u16);
    }
}

/// `y`: copy the selected lines to the system clipboard. If no clipboard
/// exists on this machine, the selection still has to land *somewhere*
/// honest — a file in the working directory, with the path in the status.
fn yank(app: &mut App) {
    let Some(lines) = draw::pane_lines(app) else {
        app.status = String::from("yank needs a list pane (Events/UART/Result)");
        return;
    };
    let (a, b) = draw::visual_range(app).unwrap_or((0, 0));
    let (a, b) = (a.min(lines.len()), b.min(lines.len()));
    if a >= b {
        app.status = String::from("nothing selected");
        return;
    }
    let text = lines[a..b].join("\n");
    match copy_to_clipboard(&text) {
        Ok(how) => {
            app.status = format!("yanked {} line(s) -> {how}", b - a);
        }
        Err(why) => {
            let path = std::env::current_dir()
                .map(|d| d.join("bpic-yank.txt"))
                .unwrap_or_else(|_| std::path::PathBuf::from("bpic-yank.txt"));
            match std::fs::write(&path, &text) {
                Ok(()) => {
                    app.status = format!(
                        "clipboard unavailable ({why}); wrote {} to {}",
                        b - a,
                        path.display()
                    )
                }
                Err(e) => app.status = format!("yank failed: clipboard: {why}; file: {e}"),
            }
        }
    }
    app.visual = false;
}

/// Copy text to the system clipboard. Windows uses the Win32 clipboard
/// directly (zero dependencies, same philosophy as the rest of the crate);
/// Unix tries `wl-copy` then `xclip`, and reports failure otherwise so the
/// caller can fall back to a file.
#[cfg(windows)]
fn copy_to_clipboard(text: &str) -> std::result::Result<String, String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GlobalAlloc(flags: u32, size: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn SetClipboardData(fmt: u32, mem: *mut c_void) -> *mut c_void;
    }
    const GMEM_MOVEABLE: u32 = 0x0002;
    const CF_UNICODETEXT: u32 = 13;

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(String::from("OpenClipboard failed"));
        }
        let rc = (|| {
            EmptyClipboard();
            let bytes = wide.len() * 2;
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if mem.is_null() {
                return Err(String::from("GlobalAlloc failed"));
            }
            let dst = GlobalLock(mem) as *mut u16;
            if dst.is_null() {
                return Err(String::from("GlobalLock failed"));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            GlobalUnlock(mem);
            if SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                return Err(String::from("SetClipboardData failed"));
            }
            Ok(())
        })();
        CloseClipboard();
        rc?;
    }
    Ok(String::from("system clipboard"))
}

#[cfg(not(windows))]
fn copy_to_clipboard(text: &str) -> std::result::Result<String, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut last = String::from("no clipboard tool found");
    for (tool, args) in [
        ("wl-copy", vec![]),
        ("xclip", vec!["-selection", "clipboard"]),
    ] {
        let Ok(mut child) = Command::new(tool)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            last = format!("{tool} not available");
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(text.as_bytes()).is_err() {
                last = format!("{tool} rejected the text");
                let _ = child.wait();
                continue;
            }
        }
        match child.wait() {
            Ok(st) if st.success() => return Ok(String::from(tool)),
            Ok(_) => last = format!("{tool} exited non-zero"),
            Err(e) => last = format!("{tool}: {e}"),
        }
    }
    Err(last)
}

/// Last-resort error surface for a double-clicked Windows exe, where std
/// streams go nowhere: log file + message box. A no-op elsewhere.
pub fn report_fatal(msg: &str) {
    win_console::fatal(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusing_a_mode_never_changes_the_active_mode() {
        let mut app = App::new("cyg", 1, "R-T");
        app.mode_selected = StationMode::ALL
            .iter()
            .position(|m| *m == StationMode::Online)
            .unwrap();
        select_mode(&mut app);
        assert_eq!(app.mode, StationMode::Sim);
        assert!(app.status.contains("refused"), "{}", app.status);
        assert!(
            app.status.contains("run --mode online"),
            "the refusal must carry its reason: {}",
            app.status
        );
        assert!(!app.mode_open, "the picker closes after applying");
    }

    #[test]
    fn selecting_the_current_mode_says_so_instead_of_moving() {
        let mut app = App::new("cyg", 1, "R-T");
        app.mode_selected = 0;
        select_mode(&mut app);
        assert_eq!(app.mode, StationMode::Sim);
        assert!(app.status.contains("already in SIM"), "{}", app.status);
    }
    fn temp_data_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bpic-signin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sign_in_verifies_against_the_user_store() {
        let dd = temp_data_dir("ok");
        let mut store = crate::users::UserStore::default();
        store.add("eng1", crate::users::Role::Engineer, "hunter2").unwrap();
        store.add("op1", crate::users::Role::Operator, "op-pass").unwrap();
        store.save(&dd).unwrap();

        let mut app = App::new("cyg", 1, "R-T");
        app.data_dir = dd.clone();

        // wrong password: the overlay stays open, the error says why, and the
        // typed password is consumed either way
        app.login_open = true;
        app.login_name = "eng1".into();
        app.login_pw = "nope".into();
        try_sign_in(&mut app);
        assert!(app.session.is_none());
        assert!(app.login_open);
        assert_eq!(
            app.login_error.as_deref(),
            Some("wrong username or password")
        );
        assert!(app.login_pw.is_empty());

        // right password, engineer: session holds name+role, overlay closes
        app.login_pw = "hunter2".into();
        try_sign_in(&mut app);
        assert!(!app.login_open);
        assert_eq!(
            app.session,
            Some(Session {
                name: "eng1".into(),
                role: Role::Engineer
            })
        );
        assert!(app.status.contains("signed in eng1"));

        // the operator account verifies too — its role is just narrower
        app.session = None;
        app.login_name = "op1".into();
        app.login_pw = "op-pass".into();
        try_sign_in(&mut app);
        assert_eq!(app.session.map(|s| s.role), Some(Role::Operator));
        std::fs::remove_dir_all(&dd).ok();
    }

    #[test]
    fn the_session_state_round_trips_mode_pane_and_recipe() {
        let dd = temp_data_dir("session");
        let mut app = App::new("cyg", 1, "R-T");
        app.data_dir = dd.clone();
        app.view = View::Mcu;
        app.recipe_path = Some(String::from("/plans/lot42.yaml"));
        save_session(&app);
        let s = crate::persist::ConsoleState::load(&dd).unwrap();
        assert_eq!(s.mode, "sim");
        assert_eq!(
            s.pane,
            View::ALL.iter().position(|v| *v == View::Mcu).unwrap() as u8
        );
        assert_eq!(s.last_recipe.as_deref(), Some("/plans/lot42.yaml"));
        std::fs::remove_dir_all(&dd).ok();
    }

    #[test]
    fn a_broken_store_surfaces_its_error_instead_of_signing_anyone_in() {
        let dd = temp_data_dir("broken");
        std::fs::write(dd.join("users.toml"), "not toml [[").unwrap();
        let mut app = App::new("cyg", 1, "R-T");
        app.data_dir = dd.clone();
        app.login_name = "eng1".into();
        app.login_pw = "hunter2".into();
        try_sign_in(&mut app);
        assert!(app.session.is_none());
        assert!(app.login_error.unwrap().contains("parse"));
        std::fs::remove_dir_all(&dd).ok();
    }

    #[test]
    fn a_persisted_mode_the_console_cannot_serve_never_becomes_current() {
        // A stale or hand-edited session.toml must not badge the console
        // ONLINE: the restore re-checks availability and says what it did.
        let mut app = App::new("cyg", 1, "R-RESTORE");
        let online = crate::persist::ConsoleState {
            mode: String::from("online"),
            ..Default::default()
        };
        let note = restore_mode(&mut app, &online);
        assert_eq!(app.mode, StationMode::Sim);
        assert!(note.unwrap().contains("SIM restored"));
        // A served mode restores silently.
        let sim = crate::persist::ConsoleState {
            mode: String::from("sim"),
            ..Default::default()
        };
        assert!(restore_mode(&mut app, &sim).is_none());
    }

    /// The declared TIB count reaches the console at startup: the health
    /// overlay and the settings draft both read what the config file states,
    /// so a station that declared its TIBs never renders as "not declared".
    #[test]
    fn startup_syncs_the_declared_tib_count() {
        let dd = temp_data_dir("tib-start");
        std::fs::write(
            dd.join("mcu_devices.toml"),
            "[device]\ntib_count = 4\n[[mcu]]\nlabel = \"WIB\"\nport = \"COM3\"\n",
        )
        .unwrap();
        let mut app = App::new("cyg", 1, "R-T");
        app.data_dir = dd.clone();
        start_mcu_monitor(&mut app);
        assert_eq!(app.tib_count, 4);
        std::fs::remove_dir_all(&dd).ok();
    }

    /// A config changed behind the console (an engineer editing the file in
    /// another editor) hot-reloads: the declared TIB count follows the file,
    /// never a stale copy in memory.
    #[test]
    fn an_external_config_edit_reloads_the_tib_count() {
        let dd = temp_data_dir("tib-reload");
        let path = dd.join("mcu_devices.toml");
        std::fs::write(
            &path,
            "[device]\n[[mcu]]\nlabel = \"WIB\"\nport = \"COM3\"\n",
        )
        .unwrap();
        let mut app = App::new("cyg", 1, "R-T");
        app.data_dir = dd.clone();
        start_mcu_monitor(&mut app);
        assert_eq!(app.tib_count, 0, "nothing declared yet");

        // An outside edit: declare 6 TIBs behind the WIB. The short sleep is
        // the honest simulation of "later": two writes inside one clock tick
        // share an mtime, and the reload check compares mtimes.
        std::thread::sleep(std::time::Duration::from_millis(2));
        std::fs::write(
            &path,
            "[device]\ntib_count = 6\n[[mcu]]\nlabel = \"WIB\"\nport = \"COM3\"\n",
        )
        .unwrap();
        assert!(check_mcu_reload(&mut app), "the mtime changed");
        assert_eq!(app.tib_count, 6);
        assert!(app.mcu_note.contains("config reloaded"), "{}", app.mcu_note);
        std::fs::remove_dir_all(&dd).ok();
    }
}
