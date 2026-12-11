//! Step identity, per-step UART log, result summary, calibration gate and
//! step-through debug — proved through the shipped binary, not through library
//! internals. An agent and an operator both drive this binary; the guarantees
//! below have to hold for them too.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_bpic");

fn recipe(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/recipes")
        .join(name)
}

fn tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bpic-steps-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the binary, feeding `stdin`, and return (stdout, stderr, exit code).
fn bpic(args: &[&str], stdin: &str) -> (String, String, i32) {
    let mut child = Command::new(BIN)
        .args(args)
        .env("BPIC_EXPECTED_FIXTURE_SN", "SIM-FIX-0001")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn every_step_the_journal_records_appears_in_the_uart_log() {
    // The log is a view of the journal. If the two can disagree, the log is a
    // liability rather than a debug aid.
    let dir = tmp("uart");
    let journal = dir.join("run.jsonl");
    let log_path = dir.join("run.uart.log");
    let (out, err, code) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_with_calibration.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--uart-log",
            log_path.to_str().unwrap(),
            "--run-id",
            "R-LOG",
        ],
        "",
    );
    assert_eq!(code, 0, "{out}{err}");

    let log = std::fs::read_to_string(&log_path).unwrap();
    let replay = bpic(&["replay", journal.to_str().unwrap()], "");
    let journaled: Vec<&str> = replay
        .0
        .lines()
        .map(|l| l.split_whitespace().nth(2).unwrap())
        .collect();

    for kind in [
        "run_started",
        "step_begin",
        "command_tx",
        "command_rx",
        "measurement",
        "step_end",
        "run_finished",
    ] {
        assert!(
            journaled.contains(&kind),
            "journal lacks {kind}: {}",
            replay.0
        );
        // Each kind must be visible in the log too, labelled with its step.
        assert!(log.contains(kind), "log lacks {kind}:\n{log}");
    }
    // And the log names the step, not just the event kind.
    assert!(log.contains("step 0:fixture_sn"), "{log}");
    assert!(log.contains("step 2:cal_evidence"), "{log}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_step_through_run_stops_where_the_operator_stopped_it() {
    // Debug single-step: the operator answers the prompt, and stopping is
    // recorded as a deliberate stop rather than being silently swallowed.
    let dir = tmp("step");
    let journal = dir.join("run.jsonl");
    let (out, err, code) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_identity.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--run-id",
            "R-STEP",
            "--step",
        ],
        "q\n",
    );
    // Non-zero: a run the operator stopped is not a clean run.
    assert_ne!(code, 0, "{out}{err}");
    assert!(out.contains("result        : incomplete"), "{out}{err}");
    assert!(
        out.contains("operator stopped the run"),
        "the stop must be attributed: {out}{err}"
    );
    let replay = bpic(&["replay", journal.to_str().unwrap()], "");
    assert!(
        replay.0.contains("not_run"),
        "the stopped step must be in the journal:\n{}",
        replay.0
    );
    // No step actually ran.
    assert!(
        !replay.0.contains("command_tx"),
        "a stopped run must not reach the fixture:\n{}",
        replay.0
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unrecognised_debug_input_is_refused_rather_than_injected() {
    // The gate is a control surface. A client that pipes garbage in must not be
    // able to make the station do something the operator did not ask for.
    let dir = tmp("gate");
    let journal = dir.join("run.jsonl");
    let (_out, err, _code) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_identity.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--run-id",
            "R-GATE",
            "--step",
        ],
        "hold_station_now\n",
    );
    assert!(
        err.contains("unrecognised input"),
        "the refusal must be stated: {err}"
    );
    assert!(err.contains("refusing to inject"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_recipe_that_requires_calibration_refuses_an_uncalibrated_fixture() {
    // The vendor calibration modules fail with "--FAIL--NO factor"; the
    // equivalent here is a refusal that quotes the fixture's own answer.
    let dir = tmp("cal");
    let journal = dir.join("run.jsonl");
    let (out, err, code) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_with_calibration.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--run-id",
            "R-NOCAL",
            "--scenario",
            "uncalibrated",
        ],
        "",
    );
    assert_eq!(code, 1, "a failed run is non-zero: {out}{err}");
    assert!(out.contains("result        : fail"), "{out}{err}");
    assert!(
        out.contains("no calibration factors"),
        "the refusal must carry the evidence: {out}"
    );

    // The same recipe on a calibrated fixture passes, so the gate is about the
    // fixture, not about the recipe being broken.
    let dir2 = tmp("calok");
    let ok = dir2.join("run.jsonl");
    let (out2, _, code2) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_with_calibration.yaml").to_str().unwrap(),
            "--journal",
            ok.to_str().unwrap(),
            "--run-id",
            "R-CALOK",
        ],
        "",
    );
    assert_eq!(code2, 0, "{out2}");
    assert!(out2.contains("result        : pass"), "{out2}");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&dir2).ok();
}

#[test]
fn the_result_command_reads_a_journal_back_without_trusting_it_to_pass() {
    let dir = tmp("result");
    let journal = dir.join("run.jsonl");
    let (out, err, code) = bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_identity.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--run-id",
            "R-RES",
        ],
        "",
    );
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("result        : pass"), "{out}");
    assert!(out.contains("steps         :"), "{out}");

    // An empty journal is not a passing run.
    let empty = dir.join("empty.jsonl");
    std::fs::write(&empty, "").unwrap();
    let (e_out, _, e_code) = bpic(&["result", empty.to_str().unwrap()], "");
    assert_ne!(e_code, 0, "{e_out}");
    assert!(e_out.contains("incomplete"), "{e_out}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_uart_log_command_writes_only_when_asked() {
    // `uart-log` without `--out` must not create a file: a read-only tool that
    // writes is a tool a client should not be allowed to run unattended.
    let dir = tmp("uartcmd");
    let journal = dir.join("run.jsonl");
    bpic(
        &[
            "run",
            "--recipe",
            recipe("fixture_identity.yaml").to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--run-id",
            "R-U",
        ],
        "",
    );
    let derived = dir.join("run.jsonl.uart.log");
    std::fs::remove_file(&derived).ok();

    let (out, err, code) = bpic(&["uart-log", journal.to_str().unwrap()], "");
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("step_begin"), "{out}");
    assert!(
        !derived.exists(),
        "stdout-only must not write the derived log"
    );

    let target = dir.join("elsewhere.log");
    let (out, err, code) = bpic(
        &[
            "uart-log",
            journal.to_str().unwrap(),
            "--out",
            target.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(code, 0, "{out}{err}");
    assert!(target.exists());
    std::fs::remove_dir_all(&dir).ok();
}
