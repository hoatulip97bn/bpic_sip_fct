//! Model Context Protocol surface for the BPIC station application.
//!
//! *Owns:* JSON-RPC 2.0 framing, the MCP stdio loop, and the shape of a tool
//! description.
//!
//! *Must not own:* any station logic. Sequencing, verdicts, handler contracts,
//! and journals stay in the crates that own them; this crate carries messages
//! and delegates every call to the [`server::ToolProvider`] the application
//! supplies. That is what keeps the agent surface from becoming a second copy
//! of the CLI.
//!
//! The application publishes the tools; nothing here can reach hardware,
//! because nothing here can reach a port.

pub mod protocol;
pub mod server;

pub use server::{serve, ToolDef, ToolProvider};
