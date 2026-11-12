//! `taggart-mcp`: the MCP server agents reach a store through (ARCHITECTURE
//! section 9, D12).
//!
//! A thin shim: MCP's JSON-RPC on stdin and stdout, and `taggart/1` to the
//! store's `taggartd` over its socket, starting the daemon when nobody is
//! listening. Each tool is one protocol operation under the operation's own
//! name, and a session lists those in the tier it said hello with: `read`,
//! `write` (the default) or `govern`. The principal and tier are fixed for
//! the process, as `taggart/1` fixes them for a connection.

pub mod daemon;
pub mod server;
pub mod tools;

pub use daemon::Daemon;
pub use server::{Extension, Notify, Server, Session};
