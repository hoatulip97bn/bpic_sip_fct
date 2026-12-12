//! The CLI's exit codes are an operator contract (README "Durable run path"),
//! so they are tested through the real binary rather than through the library:
//! a station controller keys off them, and a refactor of `real_main` must not be
//! able to silently turn exit 3 into exit 1.

use std::path::PathBuf;
use std::process::Command;

const RECIPE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/recipes/fixture_identity.yaml"
);

fn bpic() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bpic"))
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("bpic-exit-{name}-{}", std::process::id()))
}

/// G2/X1: a journal whose parent is not a directory is a lost mount. The run
/// must refuse, must exit 3, and must create nothing.
#[test]
fn preflight_refusal_exits_3_and_creates_nothing() {
    let dir = scratch("refused");
    let _ = std::fs::remove_dir_all(&dir);
    let journal = dir.join("lost-mount").join("j.jsonl");
    assert!(
        !journal.exists(),
        "test precondition: nothing may exist yet"
    );

    let out = bpic()
        .args([
            "run",
            "--recipe",
            RECIPE,
            "--journal",
            journal.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert_eq!(
        out.status.code(),
        Some(3),
        "preflight refusal must exit 3, got {:?}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("preflight refused"), "{stderr}");
    assert!(
        !dir.exists(),
        "preflight must never recreate a missing mount: {:?}",
        dir
    );
}

/// Every other failure keeps exit 1: only the storage refusal is distinguishable.
#[test]
fn non_storage_failure_still_exits_1() {
    let out = bpic()
        .args([
            "run",
            "--mode",
            "live",
            "--recipe",
            RECIPE,
            "--journal",
            scratch("nonstorage").join("j.jsonl").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The CLI's *default* journal lives under the data directory
/// (`<data-dir>/logs/bpic-journal.jsonl`), so a run from any working
/// directory lands in the install's logs folder — and the logs folder is
/// created when missing (the data dir is the app's own territory; an
/// explicit `--journal` is still never rerouted and its directory still
/// never created, S1).
#[test]
fn default_journal_lives_under_the_data_dir() {
    let dir = scratch("relative");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = bpic()
        .current_dir(&dir)
        .args([
            "run",
            "--data-dir",
            dir.join("data").to_str().unwrap(),
            "--recipe",
            RECIPE,
            "--run-id",
            "R-RELATIVE",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        dir.join("data/logs/bpic-journal.jsonl").is_file(),
        "journal not written under the data dir"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The mapping must not break the happy path.
#[test]
fn successful_run_exits_0() {
    let dir = scratch("ok");
    let _ = std::fs::remove_dir_all(&dir);
    // A run may not create the directory its journal lives in (S1): the
    // operator, not the engine, mounts the journal volume.
    std::fs::create_dir_all(&dir).unwrap();
    let out = bpic()
        .args([
            "run",
            "--recipe",
            RECIPE,
            "--journal",
            dir.join("j.jsonl").to_str().unwrap(),
            "--run-id",
            "R-EXIT",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("journal durable: true"), "{stdout}");
    std::fs::remove_dir_all(&dir).ok();
}

/// `bpic users add --password-stdin` creates `<data-dir>/users.toml` with no
/// plaintext password in it; `users list` reads the account back; a duplicate
/// add is refused; `users remove` clears it. The console only ever reads this
/// file — accounts are made deliberately, from the CLI.
#[test]
fn users_cli_round_trips_through_the_data_dir() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = scratch("users");
    let _ = std::fs::remove_dir_all(&dir);
    let dd = dir.join("data");

    let add = |name: &str, role: &str| {
        let mut child = bpic()
            .args([
                "--data-dir",
                dd.to_str().unwrap(),
                "users",
                "add",
                "--name",
                name,
                "--role",
                role,
                "--password-stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"s3cret-pw\n").unwrap();
        child.wait_with_output().unwrap()
    };

    let out = add("eng1", "engineer");
    assert!(
        out.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // the account file exists and holds no plaintext password
    let text = std::fs::read_to_string(dd.join("users.toml")).unwrap();
    assert!(text.contains("eng1"));
    assert!(!text.contains("s3cret"), "plaintext password reached disk");

    // list shows the name and role tag, never the secret
    let out = bpic()
        .args(["--data-dir", dd.to_str().unwrap(), "users", "list"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success());
    assert!(stdout.contains("eng1") && stdout.contains("ENG"), "{stdout}");
    assert!(!stdout.contains("s3cret"));

    // a duplicate name is refused and does not replace the account
    let out = add("eng1", "operator");
    assert!(!out.status.success(), "duplicate add must be refused");
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));

    // remove clears the account
    let out = bpic()
        .args([
            "--data-dir",
            dd.to_str().unwrap(),
            "users",
            "remove",
            "--name",
            "eng1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let out = bpic()
        .args(["--data-dir", dd.to_str().unwrap(), "users", "list"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(stdout.contains("no users"), "{stdout}");

    std::fs::remove_dir_all(&dir).ok();
}
