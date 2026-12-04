//! Trovato MCP Server Library
//!
//! This library exposes the MCP server internals for integration testing.
//! The main entry point for running the server is the `trovato-mcp` binary.
//! The tools themselves live in the kernel's registry
//! (`trovato_kernel::tools`); this crate projects them over MCP.

pub mod auth;
pub mod resources;
pub mod server;
pub mod support;
