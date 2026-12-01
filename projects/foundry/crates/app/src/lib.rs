//! Application layer: use cases and ports.
//!
//! The application layer orchestrates domain objects and talks to the outside
//! world only through traits declared here. It does not know whether storage is
//! Postgres or memory, whether events go to Kafka or an in-process channel.

pub mod account_service;
pub mod agent_admin;
pub mod arche_merge;
pub mod auth;
pub mod auth_service;
pub mod code_comment;
pub mod commands;
pub mod error;
pub mod git_merge_request;
pub mod issue_service;
pub mod ports;
pub mod project_service;
pub mod quality_service;
pub mod task;
pub mod task_link;
pub mod trigger;
pub mod workflow;

pub use account_service::*;
pub use agent_admin::*;
pub use arche_merge::*;
pub use auth::*;
pub use auth_service::*;
pub use code_comment::*;
pub use commands::*;
pub use error::*;
pub use git_merge_request::*;
pub use issue_service::*;
pub use ports::*;
pub use project_service::*;
pub use quality_service::*;
pub use task::*;
pub use task_link::*;
pub use trigger::*;
pub use workflow::*;
