//! One CLI entry point (plan §4). Offline surface: doctor, lint, run --mode
//! sim, replay, diff, ui-preview, ui-layout, handler-check, and `mcp`. The
//! only live I/O path is `uart-test` — a narrow, allow-listed engineering
//! probe (see `uart_test`); production modes are added behind preflight
//! in later increments.
//!
//! This file only parses arguments, prints a [`bpic::tools::Report`], and maps
//! an [`Outcome`] to an exit status. The work lives in `tools`, which the MCP
//! server calls too — so an agent cannot see a behaviour the CLI does not have.
//!
//! On Windows the binary is a GUI-subsystem exe: double-clicking it (no
//! console yet) makes `bpic tui` allocate one and draw into it, so a click
//! opens the station console instead of a flash of cmd. Launched from a
//! terminal it behaves exactly like a console exe.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};

use bpic::tools::{self, Outcome, Report};
use bpic::uart_log;

#[derive(Parser)]
#[command(
    name = "bpic",
    version,
    about = "BPIC unified Rust station (R1 offline slice)",
    long_about = "Running `bpic` with no subcommand opens the interactive station console. The subcommands are the backend surface: the same session, executor and event rules the console drives, usable headless, scripted, or over MCP."
)]
struct Cli {
    /// Station data directory: run journals, UART logs, manifests, console
    /// run journals, user recipes and the MCU config live under it. Default:
    /// $BPIC_DATA_DIR, else the platform app-data directory (%LOCALAPPDATA%\bpic
    /// on Windows, ~/.local/share/bpic elsewhere).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Omit to open the interactive console (`bpic tui`).
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read-only station/profile sanity checks. Never energizes (plan §4).
    Doctor {
        /// Station profile: cyg | tt (adapter selection only; signed profile
        /// binding lands with station_io manifests)
        #[arg(long, default_value = "cyg")]
        profile: String,
        #[arg(long)]
        read_only: bool,
    },
    /// Lint a recipe against a profile's known capabilities.
    Lint {
        recipe: PathBuf,
        #[arg(long, default_value = "cyg")]
        profile: String,
    },
    /// Run a recipe. SIM (default): deterministic journal, no device handles.
    /// ONLINE (Windows): the same recipe against the fixture link declared in
    /// the data dir's `mcu_devices.toml`.
    Run {
        /// Run mode: `sim` (default) or `online` (Windows only; needs a
        /// configured fixture link).
        #[arg(long, default_value = "sim")]
        mode: String,
        #[arg(long, default_value = "cyg")]
        profile: String,
        #[arg(long, default_value = "ok")]
        scenario: String,
        /// Recipe file (identity flow family)
        #[arg(long)]
        recipe: PathBuf,
        /// Journal output path. Default: <data-dir>/logs/bpic-journal.jsonl.
        /// An explicit path is never rerouted through the data directory and
        /// its parent is never created (S1: the operator mounts the journal
        /// volume; a run on an unmounted volume fails loudly).
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "R-LOCAL")]
        run_id: String,
        /// Handler bundle to pin in the run manifest (G4 profile)
        #[arg(long)]
        handler: Option<PathBuf>,
        /// UI layout bundle to pin in the run manifest (G5 profile)
        #[arg(long)]
        ui: Option<PathBuf>,
        /// Offline debug only: append without fsync. Never use for a run whose
        /// result must survive a power cut (G2).
        #[arg(long)]
        buffered: bool,
        /// Write the human-readable per-step UART log here. Defaults to the
        /// journal path plus `.uart.log`.
        #[arg(long)]
        uart_log: Option<PathBuf>,
        /// Step-through debug: pause before each step and wait for the operator.
        /// Sim only. Anything other than an explicit continue/stop is refused.
        #[arg(long)]
        step: bool,
    },
    /// Replay a journal: same parser, no transmission (plan §4).
    Replay { journal: PathBuf },
    /// First divergence between two journals (plan §4 diff, event-level).
    Diff { a: PathBuf, b: PathBuf },
    /// Resolve the deterministic UI layout for a terminal width (G5).
    UiLayout {
        profile: PathBuf,
        #[arg(long)]
        width: u16,
    },
    /// Render the operator view headlessly at a given size (X4). Same frame the
    /// terminal would draw; `--replay` derives it from a journal.
    UiPreview {
        /// UI layout profile (G5)
        profile: PathBuf,
        /// Journal to derive the view from (read-only)
        #[arg(long)]
        replay: Option<PathBuf>,
        #[arg(long, default_value_t = 80)]
        width: u16,
        #[arg(long, default_value_t = 24)]
        height: u16,
    },
    /// Validate an editable handler profile (G4); never talks to a handler.
    HandlerCheck { profile: PathBuf },
    /// Print the per-step UART log derived from a journal. Read-only.
    UartLog {
        journal: PathBuf,
        /// Write it here instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// What a run amounted to, from its journal: counts, first failure, verdict.
    Result {
        journal: PathBuf,
        /// Write the summary here as well as stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Interactive station console (crossterm + ratatui): eight sim sites,
    /// live-streamed events, per-site UART/result panes. SIM-only like `run`;
    /// every line shown is a recorded event, and the run journals what it showed.
    Tui {
        /// Station profile: cyg | tt (adapter selection only)
        #[arg(long, default_value = "cyg")]
        profile: String,
        /// Recipe file (identity flow family). Omit to use the bundled
        /// fixture_identity.yaml (searched in the working directory, in
        /// <data-dir>/recipes, next to the executable, and in
        /// examples/recipes; the embedded default is the last resort).
        #[arg(long)]
        recipe: Option<PathBuf>,
        /// Initial sim scenario: ok | missing-suffix | wrong-fixture |
        /// partial-frame | uncalibrated
        #[arg(long, default_value = "ok")]
        scenario: String,
        /// How many sites the console drives
        #[arg(long, default_value_t = 8)]
        sites: u16,
        #[arg(long)]
        run_id: Option<String>,
        /// Load a finished journal into the console read-only instead of running
        #[arg(long)]
        replay: Option<PathBuf>,
    },
    /// Serve the Model Context Protocol over stdio, so an agent can drive the
    /// offline surface. stdout carries the protocol only.
    Mcp,
    /// Live UART probe (engineering, Windows only): send allow-listed
    /// read-only `tt_*` commands to a fixture COM port and print the parsed
    /// responses. No recipe, no journal, no verdict — C1 evidence gathering,
    /// not a station run. Commands outside the read-only allow-list need
    /// `--allow-write`; the hard deny-list (reset / write / power / motion /
    /// counter / baud-select) is never sent, flag or no flag.
    UartTest {
        /// Fixture MCU COM port (e.g. COM3)
        #[arg(long, default_value = "COM3")]
        port: String,
        /// Baud rate; the WIB fixture link is 230400 8N1
        #[arg(long, default_value_t = 230400)]
        baud: u32,
        /// Commands to send (default: the read-only allow-list — tt_info,
        /// tt_brddetect, tt_rfixture_station, tt_read_calibration_values)
        #[arg(long)]
        cmds: Vec<String>,
        /// Per-command response timeout, in milliseconds
        #[arg(long, default_value_t = 4000)]
        timeout_ms: u64,
        /// Machine-readable output (one JSON object per command)
        #[arg(long)]
        json: bool,
        /// Allow commands outside the read-only allow-list. The deny-list
        /// still applies: reset/write/power/motion/counter/baud-select are
        /// refused even with this flag.
        #[arg(long)]
        allow_write: bool,
    },
    /// Station user accounts for the console's engineer gate
    /// (`<data-dir>/users.toml`). The console itself never creates accounts:
    /// an account is made here, deliberately, by whoever administers the PC.
    Users {
        #[command(subcommand)]
        command: UsersCmd,
    },
}

#[derive(clap::Subcommand)]
enum UsersCmd {
    /// Add a station user. The password is read from a hidden tty prompt,
    /// or from stdin with --password-stdin (for provisioning scripts).
    Add {
        #[arg(long)]
        name: String,
        /// operator | engineer
        #[arg(long)]
        role: String,
        /// Read the password from stdin (first line) instead of prompting
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove a station user
    Remove {
        #[arg(long)]
        name: String,
    },
    /// List users (names + roles — never secrets)
    List,
}

fn main() {
    if let Err(e) = real_main() {
        report_error(&e);
        // Exit codes are part of the operator contract, not an implementation
        // detail: a storage preflight refusal exits 3 (see `durable::exit_code`).
        std::process::exit(bpic::durable::exit_code(&e) as i32);
    }
}

/// `eprintln!` panics when the standard streams are invalid handles — which
/// is exactly the state of a double-clicked GUI-subsystem exe before the
/// console exists. Never panic on the error path: surface the message where
/// someone can still see it.
fn report_error(e: &bpic_domain::Error) {
    #[cfg(windows)]
    {
        if win_console_available() {
            eprintln!("error: {e}");
        } else {
            bpic::tui::report_fatal(&format!("error: {e}"));
        }
    }
    #[cfg(not(windows))]
    eprintln!("error: {e}");
}

#[cfg(windows)]
fn win_console_available() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> isize;
    }
    unsafe { GetConsoleWindow() != 0 }
}

fn real_main() -> bpic_domain::Result<()> {
    let cli = Cli::parse();
    // One data directory for the whole install: logs, recipes, MCU config.
    // Resolved once here so every subcommand and the console agree.
    let dd = bpic::paths::data_dir(cli.data_dir.as_deref());
    // No subcommand: the console is the front door. The CLI subcommands are
    // the backend surface — same session, same events, headless.
    if cli.cmd.is_none() {
        return tui_cmd(None, dd);
    }
    match cli.cmd.unwrap() {
        Cmd::Users { command } => users_cmd(command, &dd),
        Cmd::Mcp => {
            // stdin/stdout are the protocol. Anything printed here would
            // corrupt the stream for the client, so diagnostics go to stderr
            // only (inside the server, and in `main`'s error path).
            bpic_mcp::serve(
                &bpic::mcp::Provider,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )?;
            Ok(())
        }
        Cmd::Doctor {
            profile,
            read_only: _,
        } => finish(tools::doctor(&profile)),
        Cmd::Lint { recipe, .. } => finish(tools::lint(&recipe)?),
        Cmd::Tui {
            profile,
            recipe,
            scenario,
            sites,
            run_id,
            replay,
        } => tui_cmd(
            Some(tui_args(
                profile, recipe, scenario, sites, run_id, replay, dd.clone(),
            )),
            dd,
        ),
        Cmd::Run {
            mode,
            profile,
            scenario,
            recipe,
            journal,
            run_id,
            handler,
            ui,
            buffered,
            uart_log,
            step,
        } => {
            let scenario = bpic::scenario_from(&scenario)?;
            let expected = std::env::var("BPIC_EXPECTED_FIXTURE_SN").ok();
            // The default journal lives under the data directory; an explicit
            // one is taken as given (S1 — see the flag's help).
            let journal = match journal {
                Some(j) => j,
                None => {
                    bpic::paths::ensure_logs_dir(&dd)?;
                    bpic::paths::default_journal(&dd)
                }
            };
            // One durable path shared with the integration tests and the MCP
            // server: preflight (G2/X1), pinned manifest (G1/G7), journaled
            // events under bounded trace accounting (G9).
            let step_mode = if step {
                bpic::durable::StepMode::StepByStep {
                    input: Box::new(std::io::stdin().lock()),
                    out: Box::new(std::io::stderr()),
                }
            } else {
                bpic::durable::StepMode::Run
            };
            // The device config for `--mode online`: the station's one
            // statement of how it is wired (the console reads the same file).
            // SIM runs ignore it.
            let devices = dd.join("mcu_devices.toml");
            finish(tools::run(bpic::durable::RunRequest {
                run_id: &run_id,
                mode: &mode,
                adapter: &profile,
                devices: Some(devices.as_path()),
                recipe: &recipe,
                handler: handler.as_deref(),
                ui: ui.as_deref(),
                scenario,
                expected_sn: expected.as_deref(),
                journal: &journal,
                buffered,
                // Default: derived from the journal, so a run always leaves a
                // log an operator can tail without passing two flags.
                uart_log: Some(uart_log.as_deref().unwrap_or(&uart_log::path_for(&journal))),
                step_mode,
            })?)
        }
        Cmd::Replay { journal } => finish(tools::replay(&journal)?),
        Cmd::Diff { a, b } => finish(tools::diff(&a, &b)?),
        Cmd::UiLayout { profile, width } => finish(tools::ui_layout(&profile, width)?),
        Cmd::UiPreview {
            profile,
            replay,
            width,
            height,
        } => finish(tools::ui_preview(
            &profile,
            replay.as_deref(),
            width,
            height,
        )?),
        Cmd::HandlerCheck { profile } => finish(tools::handler_check(&profile)?),
        Cmd::UartLog { journal, out } => match out {
            Some(o) => finish(tools::uart_log_to(&journal, &o)?),
            None => finish(tools::uart_log(&journal)?),
        },
        Cmd::Result { journal, out } => {
            let report = tools::result(&journal)?;
            if let Some(o) = out {
                std::fs::write(&o, report.text())?;
            }
            finish(report)
        }
        Cmd::UartTest {
            port,
            baud,
            cmds,
            timeout_ms,
            json,
            allow_write,
        } => finish(bpic::uart_test::run(&bpic::uart_test::UartTestRequest {
            port,
            baud,
            cmds,
            timeout: std::time::Duration::from_millis(timeout_ms),
            json,
            allow_write,
        })),
    }
}

/// The console's arguments with the defaults filled in: no recipe flag →
/// the bundled identity recipe; no run id → a clock-stamped one so two
/// console sessions never write the same journal file.
fn tui_args(
    profile: String,
    recipe: Option<PathBuf>,
    scenario: String,
    sites: u16,
    run_id: Option<String>,
    replay: Option<PathBuf>,
    data_dir: PathBuf,
) -> bpic::tui::TuiArgs {
    bpic::tui::TuiArgs {
        profile,
        recipe,
        scenario,
        sites,
        run_id: run_id.unwrap_or_else(|| {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("R-TUI-{secs}")
        }),
        replay,
        data_dir,
    }
}

fn tui_cmd(args: Option<bpic::tui::TuiArgs>, dd: PathBuf) -> bpic_domain::Result<()> {
    match args {
        Some(a) => bpic::tui::run(a),
        None => bpic::tui::run(bpic::tui::TuiArgs::default_console(dd)),
    }
}

/// `bpic users …` — the account side of the engineer gate. Everything lands
/// in `<data-dir>/users.toml`; the console only ever reads it.
fn users_cmd(command: UsersCmd, dd: &Path) -> bpic_domain::Result<()> {
    use bpic::users::{Role, UserStore};

    let mut store = UserStore::load(dd)?;
    match command {
        UsersCmd::Add {
            name,
            role,
            password_stdin,
        } => {
            let role = Role::from_name(&role)
                .ok_or_else(|| format!("unknown role '{role}' — use 'operator' or 'engineer'"))?;
            let password = if password_stdin {
                let mut line = String::new();
                // Stdin's inherent read_line locks internally — no Read import
                // needed, and the lock lives exactly this long.
                std::io::stdin().read_line(&mut line)?;
                line.trim_end_matches(['\n', '\r']).to_string()
            } else {
                // Two prompts, so a mistyped password cannot lock an engineer
                // out of the very account meant to fix it.
                let p1 = bpic::users::prompt_password("password: ")?;
                let p2 = bpic::users::prompt_password("confirm:  ")?;
                if p1 != p2 || p1.is_empty() {
                    return Err("passwords differ (or are empty) — nothing was added".into());
                }
                p1
            };
            store.add(&name, role, &password)?;
            store.save(dd)?;
            println!("added {name} ({}) — sign in with L in the console", role.tag());
        }
        UsersCmd::Remove { name } => {
            if store.remove(&name) {
                store.save(dd)?;
                println!("removed {name}");
            } else {
                println!("no user '{name}' — nothing removed");
            }
        }
        UsersCmd::List => {
            if store.users.is_empty() {
                println!("no users yet — add one: bpic users add --name NAME --role engineer");
            }
            for u in &store.users {
                println!("{:<24} {}", u.name, u.role.tag());
            }
        }
    }
    Ok(())
}

/// Print a report and set the process status from its outcome.
///
/// The mapping *is* the operator contract: 0 clean, 1 diagnostics, 2
/// divergence, 3 a storage refusal. A refusal raised as an `Err` instead of a
/// report is mapped by [`bpic::durable::exit_code`] in `main`, which is the same
/// 3 — one status per meaning, whichever path produced it.
fn finish(report: Report) -> bpic_domain::Result<()> {
    for line in &report.lines {
        println!("{line}");
    }
    match report.outcome {
        Outcome::Ok => {}
        Outcome::Diagnostics => std::process::exit(1),
        Outcome::Divergence(_) => std::process::exit(2),
        Outcome::Refused => std::process::exit(bpic::durable::EXIT_PREFLIGHT_REFUSED as i32),
    }
    Ok(())
}
