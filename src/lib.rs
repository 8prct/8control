//! 8control: find, edit and secure the env vars that Claude Code, Claude Desktop,
//! Codex and MCP servers read.

pub mod cli;
pub mod ctx;
pub mod detect;
pub mod discover;
pub mod envreg;
pub mod jsonfile;
pub mod lines;
pub mod mcp;
pub mod model;
pub mod ops;
pub mod platform;
pub mod scan;
pub mod tomlfile;
pub mod tui;
pub mod write;
