//! Review comments attached to code paths and lines.
//!
//! A comment is a small discussion thread: the body plus replies, each with its
//! author and timestamp. Only the body has a lifecycle:
//! `open` (reviewer submitted) -> `resolved` (developer fixed) -> `closed`
//! (the reviewer checked the fix). Replies never change the state.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeCommentState {
    Open,
    Resolved,
    Closed,
}

impl CodeCommentState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Closed => "closed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "resolved" => Some(Self::Resolved),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// Which comments belong to the viewer's working set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodeCommentScope {
    /// Every comment on the task.
    #[default]
    All,
    /// Comments the viewer wrote.
    Mine,
    /// Comments the viewer wrote, replied to, resolved or closed.
    Related,
}

impl CodeCommentScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Mine => "mine",
            Self::Related => "related",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "mine" => Some(Self::Mine),
            "related" => Some(Self::Related),
            _ => None,
        }
    }
}

/// Stored form of a comment, before author details are attached.
#[derive(Debug, Clone)]
pub struct CodeCommentDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub task_id: Uuid,
    /// Branch the comment was written against.
    pub branch: String,
    pub path: String,
    pub line: u32,
    pub commit: String,
    pub body: String,
    pub author_id: Uuid,
    pub author_kind: String,
    pub state: CodeCommentState,
    pub outdated: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub resolved_by: Option<Uuid>,
    pub resolved_at: Option<OffsetDateTime>,
    pub closed_by: Option<Uuid>,
    pub closed_at: Option<OffsetDateTime>,
}

/// Stored form of a reply.
#[derive(Debug, Clone)]
pub struct CodeCommentReplyDAO {
    pub id: Uuid,
    pub comment_id: Uuid,
    pub author_id: Uuid,
    pub author_kind: String,
    pub body: String,
    pub created_at: OffsetDateTime,
}

/// A comment author, resolved to a human-readable account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeCommentAuthor {
    pub id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeCommentReply {
    pub id: Uuid,
    pub comment_id: Uuid,
    pub author: CodeCommentAuthor,
    pub body: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeComment {
    pub id: Uuid,
    pub project_id: Uuid,
    pub task_id: Uuid,
    /// Branch the comment was written against.
    pub branch: String,
    /// Repository-relative path the comment is attached to.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// Commit the comment was written against.
    pub commit: String,
    pub body: String,
    pub author: CodeCommentAuthor,
    pub state: CodeCommentState,
    /// The anchored line no longer exists in the current head.
    #[serde(default)]
    pub outdated: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub replies: Vec<CodeCommentReply>,
}

impl CodeComment {
    pub fn validate(&self) -> Result<(), String> {
        if self.path.trim().is_empty() {
            return Err("comment path is required".to_string());
        }
        if !valid_path(&self.path) {
            return Err(format!("invalid comment path: {}", self.path));
        }
        if self.line == 0 {
            return Err("comment line must be at least 1".to_string());
        }
        if self.body.trim().is_empty() {
            return Err("comment body is required".to_string());
        }
        Ok(())
    }
}

impl CodeCommentReply {
    pub fn validate(&self) -> Result<(), String> {
        if self.body.trim().is_empty() {
            return Err("reply body is required".to_string());
        }
        Ok(())
    }
}

/// Repository paths are relative, use `/`, and never escape the repository.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_repository_relative_paths() {
        assert!(valid_path("src/main.rs"));
        assert!(valid_path("a/b.txt"));
        assert!(!valid_path(""));
        assert!(!valid_path("/etc/passwd"));
        assert!(!valid_path("../x"));
        assert!(!valid_path("a//b"));
        assert!(!valid_path("a/./b"));
    }

    #[test]
    fn state_strings_round_trip() {
        for state in [
            CodeCommentState::Open,
            CodeCommentState::Resolved,
            CodeCommentState::Closed,
        ] {
            assert_eq!(CodeCommentState::parse(state.as_str()), Some(state));
        }
        assert_eq!(CodeCommentState::parse("other"), None);
    }
}
