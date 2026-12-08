//! Open Drive server library: router, shared state and HTTP routes.
//!
//! The binary (`main.rs`) is a thin entry point over this library so
//! integration tests (`crates/server/tests/`) can build the real router
//! against a real SQLite database.

pub mod app;
pub mod middleware;
pub mod routes;
pub mod state;
