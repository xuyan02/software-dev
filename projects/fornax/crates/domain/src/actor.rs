//! Who performed an action: a person, an agent of this platform, or the platform itself.
//!
//! `Actor` is shared by accounts, issues, projects, tasks and the quality history, so it
//! lives in its own module rather than at the crate root: every module that names it can say
//! `crate::actor::Actor`, and the crate root only re-exports the type as the contract.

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
