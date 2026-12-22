#![allow(clippy::too_many_arguments)] // pipeline helpers naturally take independent knobs; inputs are validated at the tool boundary
//! trends-mcp — keyless, local-first trend intelligence over MCP.

pub mod analytics;
pub mod config;
pub mod db;
pub mod engine;
pub mod error;
pub mod params;
pub mod server;
pub mod service;
pub mod sources;
pub mod text;
pub mod transport;
pub mod util;
