//! Domain model for Foundry.
//!
//! The domain may use I/O, async runtimes, or web frameworks when a rule needs
//! them. Prefer small, testable interfaces so the rule remains covered without
//! requiring a live database or network.

pub mod account;
pub mod agent;
pub mod arche;
pub mod code_comment;
pub mod decision;
pub mod event;
pub mod git_merge_request;
pub mod issue;
pub mod link;
pub mod project;
pub mod quality;
pub mod state_machine;
pub mod task;
pub mod task_link;
pub mod trigger;
pub mod workflow;

pub use account::*;
pub use agent::*;
pub use arche::*;
pub use code_comment::*;
pub use decision::*;
pub use event::*;
pub use git_merge_request::*;
pub use issue::*;
pub use link::*;
pub use project::*;
pub use quality::*;
pub use state_machine::*;
pub use task::*;
pub use task_link::*;
pub use trigger::*;
pub use workflow::*;

use serde::{Deserialize, Serialize};

/// Who performed an action. Humans and agents are both first-class actors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    Human { id: String, name: Option<String> },
    Agent { id: String, role: String },
    System,
}

impl Actor {
    pub fn human(id: impl Into<String>) -> Self {
        Self::Human {
            id: id.into(),
            name: None,
        }
    }

    pub fn agent(id: impl Into<String>, role: impl Into<String>) -> Self {
        Self::Agent {
            id: id.into(),
            role: role.into(),
        }
    }

    pub fn is_human(&self) -> bool {
        matches!(self, Self::Human { .. })
    }

    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent { .. })
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Human { id, .. } | Self::Agent { id, .. } => id,
            Self::System => "system",
        }
    }
}
