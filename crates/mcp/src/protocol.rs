//! The slice of JSON-RPC 2.0 and of the MCP stdio transport this server speaks.
//!
//! Deliberately hand-rolled rather than pulled from a dependency: the surface
//! is three methods, and a station controller should not widen its dependency
//! graph to borrow a framework. See `super::server` for the dispatch.

use serde_json::{json, Value};

/// The revision this server prefers.
pub const LATEST: &str = "2025-06-18";

/// Revisions this server can answer. The client's request is echoed back when
/// it names one of these, so a client that only speaks an older revision is
/// not surprised.
pub const SUPPORTED: [&str; 3] = [LATEST, "2025-03-26", "2024-11-05"];

// JSON-RPC 2.0 reserved error codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// Build a success envelope. `id` is echoed exactly as received, including
/// `null`, because the spec requires the reply to carry the request's id.
pub fn result(id: Value, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": params})
}

/// Build an error envelope.
pub fn error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

/// Read `/params/<name>` as text, or `None` when absent or not a string.
pub fn param_text<'a>(msg: &'a Value, name: &str) -> Option<&'a str> {
    msg.get("params")?.get(name)?.as_str()
}

/// Read `/params/<name>` as an integer, or `None`.
pub fn param_int(msg: &Value, name: &str) -> Option<i64> {
    msg.get("params")?.get(name)?.as_i64()
}

/// Read `/params/<name>` as an object, or `None`.
pub fn param_object<'a>(msg: &'a Value, name: &str) -> Option<&'a Value> {
    msg.get("params")?.get(name)
}

/// The method name of a request or notification, if the message has one.
pub fn method(msg: &Value) -> Option<&str> {
    msg.get("method").and_then(Value::as_str)
}
