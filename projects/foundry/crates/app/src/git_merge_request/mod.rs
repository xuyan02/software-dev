//! Git merge-request use cases and persistence port.
//!
//! This module is intentionally separate from `arche_merge`. Git MRs
//! store source-repository branches and commits, anchored review threads and
//! check evidence. Arche arche MRs keep their own tables and comments.
//!
//! The port and the commands live in `ports.rs`, the use cases in `service.rs`,
//! like `task/` and `task_link/` in this crate.

mod ports;
mod service;

pub use ports::*;
pub use service::*;
