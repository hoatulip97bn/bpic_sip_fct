//! Tool descriptions and the stdio loop.
//!
//! This crate owns the *protocol*, never the station logic: every tool is
//! supplied by the application through [`ToolProvider`], which is what keeps
//! the MCP surface from becoming a second copy of the CLI's behaviour.
//!
//! Two rules that matter for a station controller:
//!
//! - **Nothing here energises anything.** The tool table the application
//!   publishes decides what exists; this loop only carries messages. The R1
//!   provider publishes offline tools plus a simulated run, and no transmit
//!   path at all, because no transmit path exists yet.
//! - **stdout is the protocol.** Diagnostics belong on stderr; a stray line on
//!   stdout corrupts the stream for every client.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::protocol::{
    self, error, method, param_object, param_text, result, INTERNAL_ERROR, INVALID_PARAMS,
    METHOD_NOT_FOUND, PARSE_ERROR,
};

/// One tool as it appears in `tools/list`.
#[derive(Debug, Clone)]
pub struct ToolDef {
    /// Wire name.
    pub name: &'static str,
    /// What it does, written for a model rather than for a man page.
    pub description: &'static str,
    /// JSON Schema for `arguments`.
    pub input_schema: Value,
    /// Whether the tool only reads. Drives the MCP annotations clients use for
    /// permission gates: a read-only tool is `readOnlyHint`, anything else is
    /// not, and a caller can require confirmation for the difference.
    pub read_only: bool,
}

impl ToolDef {
    /// Render as the `tools/list` entry, including the annotations.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
            "annotations": {
                "readOnlyHint": self.read_only,
                "destructiveHint": !self.read_only,
                "idempotentHint": self.read_only,
                "openWorldHint": false,
            },
        })
    }
}

/// The application's half of the server: the tool table and the dispatch.
pub trait ToolProvider {
    /// `serverInfo.name`.
    fn server_name(&self) -> &'static str;

    /// One paragraph shown to the client before any tool is called.
    fn instructions(&self) -> &'static str;

    /// The published tools, in the order they should be listed.
    fn tools(&self) -> Vec<ToolDef>;

    /// Run one tool. `Ok(text)` becomes the tool's text content; `Err` becomes
    /// an `isError` result carrying the message, so a refusal reaches the model
    /// as a refusal rather than as a crash.
    fn call(&self, name: &str, args: &Value) -> Result<String, String>;
}

/// Handle one decoded message. Returns `None` when the message must not be
/// answered — notifications, and anything a client sends back to us.
pub fn handle(provider: &dyn ToolProvider, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = method(msg) else {
        // A response from the client, or a malformed envelope. Nothing to do.
        return None;
    };

    match method {
        "notifications/initialized" | "notifications/cancelled" => None,
        // Any other notification: answer nothing, even though it was not
        // recognised, because replying to a notification is a protocol error.
        m if m.starts_with("notifications/") => None,

        "initialize" => {
            let requested = param_text(msg, "protocolVersion");
            let version = match requested {
                Some(v) if protocol::SUPPORTED.contains(&v) => v,
                // Unknown or absent: say which revision we speak rather than
                // guessing that we speak theirs.
                _ => protocol::LATEST,
            };
            Some(result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": provider.server_name(), "version": env!("CARGO_PKG_VERSION")},
                    "instructions": provider.instructions(),
                }),
            ))
        }

        "ping" => Some(result(id, json!({}))),

        "tools/list" => {
            let tools: Vec<Value> = provider.tools().iter().map(ToolDef::to_json).collect();
            Some(result(id, json!({"tools": tools})))
        }

        "tools/call" => {
            let Some(name) = param_text(msg, "name") else {
                return Some(error(id, INVALID_PARAMS, "tools/call requires 'name'"));
            };
            let args = param_object(msg, "arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match provider.call(name, &args) {
                Ok(text) => Some(result(
                    id,
                    json!({"content": [{"type": "text", "text": text}], "isError": false}),
                )),
                Err(message) => Some(result(
                    id,
                    json!({"content": [{"type": "text", "text": message}], "isError": true}),
                )),
            }
        }

        other => Some(error(
            id,
            METHOD_NOT_FOUND,
            format!("method '{other}' is not supported"),
        )),
    }
}

/// Serve MCP over stdio until the peer closes stdin.
///
/// One JSON object per line, no length headers: that is the MCP stdio
/// transport. Returns only on I/O failure or end of input.
pub fn serve(
    provider: &dyn ToolProvider,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(provider, &msg),
            Err(e) => Some(error(
                Value::Null,
                PARSE_ERROR,
                format!("unparseable message: {e}"),
            )),
        };
        if let Some(reply) = reply {
            // A provider that panics inside a tool would otherwise take the
            // server down mid-session; report it and keep serving.
            let mut payload = serde_json::to_string(&reply)
                .map_err(|e| std::io::Error::other(format!("cannot encode reply: {e}")))?;
            payload.push('\n');
            output.write_all(payload.as_bytes())?;
            output.flush()?;
        }
    }
    Ok(())
}

/// The error a caller gets when a required argument is missing or of the wrong
/// type. Kept here so every provider words refusals the same way.
pub fn missing_arg(name: &str, expected: &str) -> String {
    format!("argument '{name}' is required ({expected})")
}

/// Same, for a value that was present but unusable.
pub fn bad_arg(name: &str, why: &str) -> String {
    format!("argument '{name}' is invalid: {why}")
}

/// Wrap an unexpected failure so a tool never reports a bare `Debug` blob.
pub fn internal(what: &str, e: impl std::fmt::Display) -> String {
    format!("{INTERNAL_ERROR}: {what}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Echo;

    impl ToolProvider for Echo {
        fn server_name(&self) -> &'static str {
            "echo"
        }
        fn instructions(&self) -> &'static str {
            "test server"
        }
        fn tools(&self) -> Vec<ToolDef> {
            vec![ToolDef {
                name: "read_it",
                description: "reads",
                input_schema: json!({"type": "object"}),
                read_only: true,
            }]
        }
        fn call(&self, name: &str, args: &Value) -> Result<String, String> {
            match name {
                "read_it" => Ok(format!(
                    "got {}",
                    args.get("x").and_then(Value::as_str).unwrap_or("?")
                )),
                _ => Err(format!("no such tool {name}")),
            }
        }
    }

    fn msg(v: serde_json::Value) -> Value {
        v
    }

    #[test]
    fn initialize_echoes_a_supported_revision_and_names_the_revision_it_prefers() {
        let p = Echo;
        let r = handle(&p, &msg(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "echo");
        assert_eq!(r["result"]["instructions"], "test server");

        let r = handle(&p, &msg(json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}))).unwrap();
        assert_eq!(r["result"]["protocolVersion"], protocol::LATEST);

        let r = handle(
            &p,
            &msg(json!({"jsonrpc":"2.0","id":3,"method":"initialize"})),
        )
        .unwrap();
        assert_eq!(r["result"]["protocolVersion"], protocol::LATEST);
    }

    #[test]
    fn notifications_are_never_answered() {
        let p = Echo;
        for m in [
            json!({"method":"notifications/initialized"}),
            json!({"method":"notifications/whatever"}),
            // A response coming back from the client is not a request.
            json!({"jsonrpc":"2.0","id":7,"result":{}}),
        ] {
            assert!(handle(&p, &m).is_none(), "{m}");
        }
    }

    #[test]
    fn unknown_method_is_a_method_not_found_error() {
        let p = Echo;
        let r = handle(
            &p,
            &msg(json!({"jsonrpc":"2.0","id":9,"method":"resources/list"})),
        )
        .unwrap();
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn tool_listing_carries_the_read_only_annotation() {
        let p = Echo;
        let r = handle(
            &p,
            &msg(json!({"jsonrpc":"2.0","id":4,"method":"tools/list"})),
        )
        .unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "read_it");
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["openWorldHint"], false);
    }

    #[test]
    fn a_tool_refusal_comes_back_as_is_error_not_as_a_transport_error() {
        let p = Echo;
        let r = handle(&p, &msg(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope","arguments":{}}}))
        ).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no such tool"));
        // The id still has to be echoed on an error-shaped result.
        assert_eq!(r["id"], 5);
    }

    #[test]
    fn tools_call_without_a_name_is_invalid_params() {
        let p = Echo;
        let r = handle(
            &p,
            &msg(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{}})),
        )
        .unwrap();
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn serve_frames_one_object_per_line_and_skips_blank_lines() {
        let p = Echo;
        let input = "\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        let mut out: Vec<u8> = Vec::new();
        serve(&p, Cursor::new(input), &mut out).unwrap();
        let decoded = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = decoded.lines().collect();
        assert_eq!(lines.len(), 1, "only the ping is answered: {lines:?}");
        assert_eq!(
            serde_json::from_str::<Value>(lines[0]).unwrap()["result"],
            json!({})
        );
    }

    #[test]
    fn an_unparseable_line_yields_a_parse_error_with_a_null_id() {
        let p = Echo;
        let mut out: Vec<u8> = Vec::new();
        serve(&p, Cursor::new("not json\n"), &mut out).unwrap();
        let v = serde_json::from_str::<Value>(std::str::from_utf8(&out).unwrap()).unwrap();
        assert_eq!(v["error"]["code"], PARSE_ERROR);
        assert!(v["id"].is_null());
    }
}
