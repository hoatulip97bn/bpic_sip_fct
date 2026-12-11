//! Drives the real `bpic mcp` binary over a pipe, the way an MCP client does.
//!
//! Unit tests in `bpic-mcp` prove the protocol logic; these prove the shipped
//! process actually speaks it on stdio — framing, purity of stdout, and a tool
//! call that produces a journal another tool can replay.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

/// Send a batch of requests, return one reply per line the server wrote.
///
/// Writing the whole batch before reading is safe here because the servers
/// under test answer with small frames; a client that streams would use a
/// reader thread instead.
fn ask(requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bpic"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bpic mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for r in requests {
            let mut line = serde_json::to_string(r).unwrap();
            line.push('\n');
            stdin.write_all(line.as_bytes()).expect("write request");
        }
    }
    let out = child.stdout.take().expect("stdout");
    let replies = std::io::BufReader::new(out)
        .lines()
        .map(|l| serde_json::from_str::<Value>(&l.expect("valid json frame")).expect("parse frame"))
        .collect();
    let status = child.wait_with_output().expect("wait");
    assert!(
        status.status.success(),
        "server failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    replies
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn call(id: i64, tool: &str, args: Value) -> Value {
    request(id, "tools/call", json!({"name": tool, "arguments": args}))
}

fn example(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../")
        .join(rel)
        .canonicalize()
        .unwrap_or_else(|e| {
            panic!(
                "{}: {e}",
                Path::new(env!("CARGO_MANIFEST_DIR")).join(rel).display()
            )
        })
}

#[test]
fn a_client_can_handshake_list_tools_and_call_one() {
    let replies = ask(&[
        request(
            1,
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
        ),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        request(2, "tools/list", json!({})),
        call(3, "station_capabilities", json!({})),
    ]);

    // The notification must not have been answered: four requests, three replies.
    assert_eq!(replies.len(), 3, "expected 3 replies, got {:?}", replies);

    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "bpic");
    assert!(replies[0]["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("no transmit"));

    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13, "12 read-only + run_sim");
    let writers: Vec<&str> = tools
        .iter()
        .filter(|t| t["annotations"]["readOnlyHint"] == serde_json::json!(false))
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(writers, vec!["run_sim"], "only one tool may write");
    for t in tools {
        assert!(
            t["description"].as_str().is_some_and(|d| d.len() > 20),
            "{t}"
        );
        assert!(t["inputSchema"]["type"] == "object", "{t}");
    }
    // Exactly one tool writes; it is the simulated run.
    let writers: Vec<&str> = tools
        .iter()
        .filter(|t| t["annotations"]["readOnlyHint"] == false)
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(writers, vec!["run_sim"], "{writers:?}");

    let caps: Value =
        serde_json::from_str(replies[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(caps["transmit"], false);
    assert_eq!(replies[2]["result"]["isError"], false);
}

#[test]
fn a_tool_can_run_a_simulated_run_and_another_tool_can_read_it_back() {
    let dir = std::env::temp_dir().join(format!("bpic-mcp-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.jsonl");

    let replies = ask(&[
        request(1, "initialize", json!({"protocolVersion": "2025-06-18"})),
        call(
            2,
            "run_sim",
            json!({
                "recipe_path": example("examples/recipes/fixture_identity.yaml"),
                "journal_path": journal,
                "run_id": "R-MCP",
            }),
        ),
        call(3, "replay_journal", json!({"journal_path": journal})),
        call(4, "diff_journals", json!({"a": journal, "b": journal})),
    ]);

    let run = &replies[1]["result"];
    assert_eq!(run["isError"], false, "{run}");
    let text = run["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("R-MCP complete"), "{text}");
    assert!(text.contains("journal durable: true"), "{text}");
    assert!(journal.exists());
    assert!(Path::new(&format!("{}.manifest.json", journal.display())).exists());

    let replayed = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
    // The journal the run wrote, read back through the production parser.
    assert!(replayed.contains("command_rx"), "{replayed}");
    assert!(replayed.contains("verdict"), "{replayed}");
    assert!(replayed.contains("run_finished"), "{replayed}");
    assert!(
        replayed.contains("-- ") && replayed.contains("events"),
        "{replayed}"
    );

    let diff = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(diff, "identical event streams");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refusal_reaches_the_client_as_a_tool_error_not_a_dead_connection() {
    let missing = std::env::temp_dir()
        .join("bpic-mcp-absent")
        .join("nope")
        .join("j.jsonl");
    let replies = ask(&[call(
        1,
        "run_sim",
        json!({
            "recipe_path": example("examples/recipes/fixture_identity.yaml"),
            "journal_path": missing,
        }),
    )]);
    let result = &replies[0]["result"];
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("preflight refused"),
        "{result}"
    );
    // The refusal must not have created the directory it was refused for.
    assert!(!missing.parent().unwrap().parent().unwrap().exists());
}

#[test]
fn stdout_carries_only_protocol_frames_even_for_a_tool_that_draws() {
    // `ui_preview` renders a framed screen full of box-drawing characters; on a
    // protocol connection every one of those lines still has to be one JSON
    // object, because anything else corrupts the stream for the client.
    let replies = ask(&[call(
        1,
        "ui_preview",
        json!({
            "profile_path": example("examples/ui.toml"),
            "width": 100,
            "height": 20,
        }),
    )]);
    assert_eq!(replies.len(), 1);
    let text = replies[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.lines().count() > 3,
        "expected a rendered frame, got: {text}"
    );
    // Round-trip proves the frame survived encoding.
    assert_eq!(
        serde_json::to_string(&replies[0]).unwrap().lines().count(),
        1
    );
}

#[test]
fn an_unknown_tool_is_a_tool_error_and_the_server_stays_up() {
    let replies = ask(&[
        call(1, "energize", json!({})),
        call(2, "station_doctor", json!({})),
    ]);
    assert_eq!(replies[0]["result"]["isError"], true);
    assert!(replies[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unknown tool"));
    assert_eq!(
        replies[1]["result"]["isError"], false,
        "the server survived a bad call"
    );
}
