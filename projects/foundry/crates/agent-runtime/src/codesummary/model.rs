//! The items a round works through, and how a round reads its input.

use graph_agent::{Context, NodeError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct WorkItem {
    pub(crate) kind: String,
    pub(crate) path: String,
    /// Document sections that carry the blocking review comments for this item.
    #[serde(default)]
    pub(crate) sections: Vec<String>,
}

impl WorkItem {
    pub(crate) fn file(path: impl Into<String>) -> Self {
        Self {
            kind: "file".to_owned(),
            path: path.into(),
            sections: Vec::new(),
        }
    }

    pub(crate) fn directory(path: impl Into<String>) -> Self {
        Self {
            kind: "directory".to_owned(),
            path: path.into(),
            sections: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct ReviewItem {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) sections: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct Verdict {
    pub(crate) passed: bool,
    #[serde(default)]
    pub(crate) sections: Vec<String>,
    #[serde(default)]
    pub(crate) files: Vec<ReviewItem>,
    #[serde(default)]
    pub(crate) directories: Vec<ReviewItem>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct GroupInput {
    #[serde(default)]
    pub(crate) directories: Vec<String>,
    #[serde(default)]
    pub(crate) files: Vec<String>,
    #[serde(default)]
    pub(crate) target_branch: String,
    #[serde(default)]
    pub(crate) source_git_commit: String,
}

pub(crate) fn group_input(ctx: &Context) -> Option<GroupInput> {
    ctx.var::<Value>("task_input")
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .filter(|input: &GroupInput| !input.files.is_empty())
}

/// What one run of this graph summarizes, said by the caller instead of inferred from the shape
/// of the task input.
///
/// The two rounds write to opposite places: a group commits to its own
/// `design-consistency-groups/<task-id>` branch and hands it over as a merge request, while the
/// project round commits straight to the project's `arche_branch` and creates no merge request at
/// all. That decision used to be `group_input(ctx).is_some()`, so a group task whose input lost its
/// `files` field (a renamed field, a dispatcher that sent an empty array) did not fail - it took
/// the project path, committed a group's work to the shared branch and skipped the merge request,
/// and nothing downstream could tell the difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    /// The project's own `arche_branch`: no group branch, no merge request.
    Project,
    /// One design-consistency group: its own branch and its own merge request.
    Group,
}

/// The group the round summarizes, for a group round, and `None` for the project round.
///
/// A group round whose input names no file fails here instead of falling back to the project
/// round ([`Round`]): the two write to different branches, so "the mode could not be told" is not
/// something to decide by default.
pub(crate) fn round_input(round: Round, ctx: &Context) -> Result<Option<GroupInput>, NodeError> {
    match round {
        Round::Group => {
            let input = group_input(ctx).ok_or_else(|| {
                NodeError::failed(
                    "this round summarizes one group, and its input names no file to summarize: \
                     `files` is missing or empty",
                )
            })?;
            Ok(Some(input))
        }
        Round::Project => Ok(None),
    }
}

pub(crate) fn stage_system(base: &str, stage: &str) -> String {
    let base = base.trim();
    if base.is_empty() {
        stage.to_owned()
    } else {
        format!("{base}\n\n## 当前阶段任务\n\n{stage}")
    }
}
