//! The MCP tool table: what an agent may ask this station to do.
//!
//! The published set is the whole R1 offline surface, and nothing more:
//!
//! - **Twelve read-only tools** that measure, validate, or render. They cannot
//!   change anything on the station, so a client may run them without asking a
//!   human first.
//! - **One writing tool**, `run_sim`, which creates a journal and a manifest.
//!   It is annotated as not read-only so a client's permission gate can require
//!   confirmation, and it still refuses before creating anything when durable
//!   storage cannot be proven.
//!
//! There is **no transmit, hold, abort, or calibration tool**, because no such
//! code path exists in this build. Absence is the safety property here: an
//! agent cannot reach a handler it cannot reach anyway. When live modes land,
//! adding a tool must not be a one-line change to a table — it needs a preflight
//! and a signed contract behind it (X3).
//!
//! Paths are resolved against this process's working directory, which is what
//! the client configured as `cwd`; relative paths are legitimate and common.

use std::path::PathBuf;

use serde_json::{json, Value};

use bpic_mcp::server::{bad_arg, missing_arg, ToolDef, ToolProvider};

use crate::{durable, tools};

/// Reads an argument that must be present and a string.
fn arg_str(args: &Value, name: &str) -> Result<String, String> {
    match args.get(name).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
        Some(_) => Err(bad_arg(name, "must be a non-empty string")),
        None => Err(missing_arg(name, "string")),
    }
}

/// Reads an argument that must be present and usable as a path.
fn arg_path(args: &Value, name: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(arg_str(args, name)?))
}

/// Reads an optional string argument.
fn opt_str(args: &Value, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| bad_arg(name, "must be a non-empty string")),
    }
}

/// Reads an optional path argument.
fn opt_path(args: &Value, name: &str) -> Result<Option<PathBuf>, String> {
    Ok(opt_str(args, name)?.map(PathBuf::from))
}

/// Reads an optional positive integer, or a default.
fn opt_u16(args: &Value, name: &str, default: u16) -> Result<u16, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or_else(|| bad_arg(name, "must be an integer that fits in u16")),
        Some(_) => Err(bad_arg(name, "must be an integer")),
    }
}

/// Reads an optional boolean, defaulting to `false`.
fn opt_bool(args: &Value, name: &str) -> Result<bool, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(bad_arg(name, "must be true or false")),
    }
}

fn obj(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

/// The station's MCP face. Delegates every call to [`tools`], the same functions
/// the CLI runs, so the two cannot drift.
pub struct Provider;

impl ToolProvider for Provider {
    fn server_name(&self) -> &'static str {
        "bpic"
    }

    fn instructions(&self) -> &'static str {
        "BPIC semiconductor test station, R1 offline slice. Twelve read-only \
         tools inspect, validate, and render; `run_sim` executes a recipe in \
         simulation and writes a journal plus a manifest. `result_summary` and \
         `uart_log` report what a journal amounted to and read it as an \
         operator would. There is no transmit, hold, abort, or calibration tool: \
         this server exposes simulation and evidence reading only, so nothing \
         here can move hardware. Step-through debugging is also absent: it needs \
         a human at a terminal, which a server does not have. Preferring \
         `storage_preflight` before \
         `run_sim` tells you whether a run could be recorded before attempting \
         one. Every tool returns the same text the `bpic` CLI prints, so what \
         you read here is what an operator would see."
    }

    fn tools(&self) -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "station_doctor",
                description: "Read-only sanity report: mode, adapter profile, recognised \
                              capabilities, and which station checks are still owed by the \
                              signed manifest. Never energises anything.",
                input_schema: obj(
                    json!({"profile": {"type": "string", "description": "Adapter profile: cyg | tt", "default": "cyg"}}),
                    &[],
                ),
                read_only: true,
            },
            ToolDef {
                name: "station_capabilities",
                description: "Machine-readable capabilities of this build: modes, adapters, \
                              recognised capability keys, scenarios, event and manifest schema \
                              versions, trace budgets, and the exit-code contract. Branch on \
                              this instead of parsing prose.",
                input_schema: obj(json!({}), &[]),
                read_only: true,
            },
            ToolDef {
                name: "event_schema",
                description: "The journal event JSON Schema this engine writes and validates \
                              against. Use it to check a payload before you expect it in a \
                              journal.",
                input_schema: obj(json!({}), &[]),
                read_only: true,
            },
            ToolDef {
                name: "lint_recipe",
                description: "Lint a recipe YAML against this build's capability allow-list. \
                              Reports every diagnostic instead of stopping at the first.",
                input_schema: obj(
                    json!({"recipe_path": {"type": "string", "description": "Path to the recipe YAML"}}),
                    &["recipe_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "handler_check",
                description: "Validate an editable handler profile (checksum algorithm, field \
                              order, delimiters) and report the contract status it claims. \
                              Never talks to a handler; an ILLUSTRATIVE profile cannot \
                              transmit.",
                input_schema: obj(
                    json!({"profile_path": {"type": "string", "description": "Path to the handler TOML profile"}}),
                    &["profile_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "ui_layout",
                description: "Resolve the deterministic operator-panel layout for a terminal \
                              width, and say whether that width fits the minimum supported \
                              layout.",
                input_schema: obj(
                    json!({
                        "profile_path": {"type": "string", "description": "Path to the UI layout TOML profile"},
                        "width": {"type": "integer", "description": "Terminal width in cells", "default": 80},
                    }),
                    &["profile_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "ui_preview",
                description: "Render the operator view headlessly as text, optionally derived \
                              from a journal. The same frame the terminal draws.",
                input_schema: obj(
                    json!({
                        "profile_path": {"type": "string", "description": "Path to the UI layout TOML profile"},
                        "journal_path": {"type": "string", "description": "Journal to derive the view from (read-only)"},
                        "width": {"type": "integer", "default": 80},
                        "height": {"type": "integer", "default": 24},
                    }),
                    &["profile_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "replay_journal",
                description: "Replay a journal with the production parser and de-duplicate it. \
                              One line per event: id, site, kind, payload.",
                input_schema: obj(
                    json!({"journal_path": {"type": "string", "description": "Path to the .jsonl journal"}}),
                    &["journal_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "diff_journals",
                description: "Compare two journals event by event and report the first \
                              divergence, or that the streams are identical.",
                input_schema: obj(
                    json!({
                        "a": {"type": "string", "description": "Path to the first journal"},
                        "b": {"type": "string", "description": "Path to the second journal"},
                    }),
                    &["a", "b"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "uart_log",
                description: "The per-step UART log derived from a journal: one line per event, \
                              labelled with the step it belongs to. This is the view an operator \
                              debugs with; the journal stays authoritative. Read-only: it returns \
                              text and writes no file.",
                input_schema: obj(
                    json!({"journal_path": {"type": "string", "description": "Path to the .jsonl journal"}}),
                    &["journal_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "result_summary",
                description: "What a run amounted to, from its journal: verdict (pass / fail / \
                              refused / incomplete), per-outcome step counts, the first step that \
                              did not pass and why, and the final state. An empty or truncated \
                              journal reports `incomplete`, never a pass.",
                input_schema: obj(
                    json!({"journal_path": {"type": "string", "description": "Path to the .jsonl journal"}}),
                    &["journal_path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "storage_preflight",
                description: "Measure whether durable storage could accept a journal at a path, \
                              without creating anything. Ask this before `run_sim`: a lost mount \
                              is refused here exactly as it is refused during a run.",
                input_schema: obj(
                    json!({"path": {"type": "string", "description": "Would-be journal path"}}),
                    &["path"],
                ),
                read_only: true,
            },
            ToolDef {
                name: "run_sim",
                description: "Run a recipe in simulation and record it durably: storage \
                              preflight, then a pinned runtime manifest, then journaled events \
                              under bounded trace accounting. Creates the journal and manifest; \
                              writes nothing else. Refuses before creating anything when \
                              durable storage cannot be proven. Simulation only — no hardware \
                              is touched.",
                input_schema: obj(
                    json!({
                        "recipe_path": {"type": "string", "description": "Recipe YAML defining 'fixture.identity'"},
                        "journal_path": {"type": "string", "description": "Where to write the journal"},
                        "run_id": {"type": "string", "default": "R-LOCAL"},
                        "scenario": {"type": "string", "enum": ["ok", "missing-suffix", "wrong-fixture", "partial-frame", "uncalibrated"], "default": "ok"},
                        "adapter": {"type": "string", "enum": ["cyg", "tt"], "default": "cyg"},
                        "expected_sn": {"type": "string", "description": "Expected fixture serial; defaults to BPIC_EXPECTED_FIXTURE_SN"},
                        "handler_path": {"type": "string", "description": "Handler profile to pin in the manifest"},
                        "ui_path": {"type": "string", "description": "UI layout profile to pin in the manifest"},
                        "buffered": {"type": "boolean", "default": false, "description": "Skip fsync. Debug/replay only: the run's result may not survive a power cut."},
                        "uart_log_path": {"type": "string", "description": "Where to write the human-readable per-step UART log. Omit to skip it."},
                    }),
                    &["recipe_path", "journal_path"],
                ),
                read_only: false,
            },
        ]
    }

    fn call(&self, name: &str, args: &Value) -> Result<String, String> {
        // Every branch returns a Report's text. A tool failure is an `isError`
        // result carrying the refusal, never a dead connection.
        let report = match name {
            "station_doctor" => {
                tools::doctor(&opt_str(args, "profile")?.unwrap_or_else(|| "cyg".into()))
            }
            "station_capabilities" => {
                return Ok(tools::capabilities());
            }
            "event_schema" => return Ok(tools::EVENT_SCHEMA.to_string()),
            "lint_recipe" => {
                tools::lint(&arg_path(args, "recipe_path")?).map_err(|e| e.to_string())?
            }
            "handler_check" => {
                tools::handler_check(&arg_path(args, "profile_path")?).map_err(|e| e.to_string())?
            }
            "ui_layout" => tools::ui_layout(
                &arg_path(args, "profile_path")?,
                opt_u16(args, "width", 80)?,
            )
            .map_err(|e| e.to_string())?,
            "ui_preview" => tools::ui_preview(
                &arg_path(args, "profile_path")?,
                opt_path(args, "journal_path")?.as_deref(),
                opt_u16(args, "width", 80)?,
                opt_u16(args, "height", 24)?,
            )
            .map_err(|e| e.to_string())?,
            "replay_journal" => {
                tools::replay(&arg_path(args, "journal_path")?).map_err(|e| e.to_string())?
            }
            "diff_journals" => tools::diff(&arg_path(args, "a")?, &arg_path(args, "b")?)
                .map_err(|e| e.to_string())?,
            "uart_log" => {
                tools::uart_log(&arg_path(args, "journal_path")?).map_err(|e| e.to_string())?
            }
            "result_summary" => {
                tools::result(&arg_path(args, "journal_path")?).map_err(|e| e.to_string())?
            }
            "storage_preflight" => {
                tools::storage_preflight(&arg_path(args, "path")?).map_err(|e| e.to_string())?
            }
            "run_sim" => {
                let recipe = arg_path(args, "recipe_path")?;
                let journal = arg_path(args, "journal_path")?;
                let run_id = opt_str(args, "run_id")?.unwrap_or_else(|| "R-LOCAL".into());
                let adapter = opt_str(args, "adapter")?.unwrap_or_else(|| "cyg".into());
                let scenario = crate::scenario_from(
                    &opt_str(args, "scenario")?.unwrap_or_else(|| "ok".into()),
                )
                .map_err(|e| bad_arg("scenario", &e))?;
                let expected_sn = opt_str(args, "expected_sn")?;
                let from_env = std::env::var("BPIC_EXPECTED_FIXTURE_SN").ok();
                let uart_log_path = opt_str(args, "uart_log_path")?;
                let handler = opt_path(args, "handler_path")?;
                let ui = opt_path(args, "ui_path")?;
                tools::run(durable::RunRequest {
                    run_id: &run_id,
                    mode: "sim",
                    // The MCP surface is the sim tool: a live run is an
                    // explicit operator action on the station terminal
                    // (`bpic run --mode online`), never something an agent
                    // prompt can reach.
                    devices: None,
                    adapter: &adapter,
                    recipe: &recipe,
                    handler: handler.as_deref(),
                    ui: ui.as_deref(),
                    scenario,
                    // Same default the CLI reads from the environment.
                    expected_sn: expected_sn.as_deref().or(from_env.as_deref()),
                    journal: &journal,
                    buffered: opt_bool(args, "buffered")?,
                    // Step-through is not exposed here on purpose: a paused run
                    // needs a terminal, and this server has no human on one.
                    uart_log: uart_log_path.as_deref().map(std::path::Path::new),
                    step_mode: durable::StepMode::Run,
                })
                .map_err(|e| e.to_string())?
            }
            other => return Err(format!("unknown tool '{other}'")),
        };
        Ok(report.text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: Value) -> Result<String, String> {
        Provider.call(name, &args)
    }

    #[test]
    fn the_read_only_tools_are_exactly_the_ones_that_cannot_write() {
        let t = Provider.tools();
        let writers: Vec<&str> = t.iter().filter(|d| !d.read_only).map(|d| d.name).collect();
        // One writer, and it is simulated. If this grows, it needs a preflight.
        assert_eq!(writers, vec!["run_sim"], "{writers:?}");
    }

    #[test]
    fn no_tool_can_reach_a_port() {
        let names: Vec<&str> = Provider.tools().iter().map(|d| d.name).collect();
        for forbidden in ["transmit", "hold", "abort", "calibrate", "energize", "move"] {
            assert!(
                !names.iter().any(|n| n.contains(forbidden)),
                "a '{forbidden}' tool must not exist in the offline slice: {names:?}"
            );
        }
    }

    #[test]
    fn every_published_tool_is_dispatchable() {
        // A missing file proves dispatch reached the tool rather than the
        // provider answering "unknown tool". Tools that take no meaningful
        // argument succeed, which is also proof of dispatch.
        let p = Provider;
        for tool in p.tools() {
            match p.call(tool.name, &json!({"recipe_path": "/nope.yaml"})) {
                Ok(text) => assert!(!text.is_empty(), "{} returned nothing", tool.name),
                Err(e) => assert!(
                    !e.starts_with("unknown tool"),
                    "{} is published but not dispatchable: {err}",
                    tool.name,
                    err = e
                ),
            }
        }
    }

    #[test]
    fn arguments_are_validated_rather_than_guessed() {
        let e = call("lint_recipe", json!({})).unwrap_err();
        assert!(e.contains("required"), "{e}");
        let e = call("lint_recipe", json!({"recipe_path": "  "})).unwrap_err();
        assert!(e.contains("non-empty"), "{e}");
        let e = call("ui_preview", json!({"profile_path": "x", "width": 999999})).unwrap_err();
        assert!(e.contains("u16"), "{e}");
        let e = call(
            "run_sim",
            json!({"recipe_path": "x", "journal_path": "y", "buffered": "yes"}),
        )
        .unwrap_err();
        assert!(e.contains("true or false"), "{e}");
    }

    #[test]
    fn an_unknown_scenario_is_refused_by_name() {
        let e = call(
            "run_sim",
            json!({"recipe_path": "x", "journal_path": "y", "scenario": "nope"}),
        )
        .unwrap_err();
        assert!(e.contains("unknown scenario"), "{e}");
    }

    #[test]
    fn a_lost_mount_is_refused_and_nothing_is_created() {
        let dir = std::env::temp_dir().join(format!("bpic-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let missing = dir.join("nope/journal.jsonl");
        let out = call("storage_preflight", json!({"path": missing})).unwrap();
        assert!(out.contains("refused"), "{out}");
        assert!(out.contains("wrote nothing"), "{out}");
        assert!(!dir.join("nope").exists());
    }
}
