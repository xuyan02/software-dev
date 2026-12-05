//! Git merge requests.
//!
//! This subsystem is independent from Arche arche merge requests. It
//! stores source-repository merge metadata, anchored review threads and check
//! evidence in Foundry, while the Git objects stay in the source repository.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// Upper bounds for the free-text evidence a merge request carries.
///
/// `log`, `patch`, `body` and `resolution` are written verbatim by callers (CI output, a
/// whole `git diff`, a review comment), stored in the same row as the review state and read
/// back as a whole by `detail`. Without a bound one request can carry arbitrarily more bytes
/// than the object it describes, and every read of the request pays for it. The numbers are
/// generous enough for a real review round (a 16 MiB patch is far above the largest change
/// this repository has reviewed) and small enough that one request cannot store an unbounded
/// blob per write.
pub const MAX_REVIEW_COMMENT_BODY: usize = 64 * 1024;
pub const MAX_REVIEW_RESOLUTION: usize = 8 * 1024;
pub const MAX_CHECK_SUMMARY: usize = 8 * 1024;
pub const MAX_CHECK_COMMAND: usize = 4 * 1024;
pub const MAX_CHECK_LOG: usize = 1024 * 1024;
pub const MAX_GIT_REF: usize = 512;
pub const MAX_DIFF_PATCH: usize = 16 * 1024 * 1024;

fn check_length(field: &str, value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err(format!(
            "{field} is {} bytes, the limit is {max}",
            value.len()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitMergeRequestStatus {
    Open,
    Merged,
}

impl GitMergeRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Merged => "merged",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "merged" => Some(Self::Merged),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequestDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    /// Review task that owns workflow state and approvals.
    #[serde(default)]
    pub task_id: Option<Uuid>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub head_commit: String,
    pub status: GitMergeRequestStatus,
    pub created_by: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(default)]
    pub approved_by: Option<Uuid>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub approved_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub merge_commit: Option<String>,
    /// Account that executed the merge. Separate from `approved_by`: the approver names the
    /// head it reviewed, the merger is whoever moved the branch. Dropping the caller's id made
    /// the most consequential write of the subsystem the only one without an actor.
    #[serde(default)]
    pub merged_by: Option<Uuid>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub merged_at: Option<OffsetDateTime>,
    /// Review URL created upstream by Git delivery, when there is one.
    #[serde(default)]
    pub delivery_url: Option<String>,
}

impl GitMergeRequestDAO {
    /// Consume the row to answer its read model; see `ArcheMergeRequestDAO::into_view`.
    pub fn into_view(self) -> GitMergeRequest {
        self.into()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("merge request title is required".to_string());
        }
        if self.source_branch.trim().is_empty() || self.target_branch.trim().is_empty() {
            return Err("source and target branches are required".to_string());
        }
        if self.source_branch == self.target_branch {
            return Err("source and target branch must be different".to_string());
        }
        if self.base_commit.trim().is_empty() || self.head_commit.trim().is_empty() {
            return Err("base and head commits are required".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequest {
    pub id: Uuid,
    pub project_id: Uuid,
    pub task_id: Option<Uuid>,
    pub title: String,
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub head_commit: String,
    pub status: GitMergeRequestStatus,
    pub created_by: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub approved_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub approved_at: Option<OffsetDateTime>,
    pub merge_commit: Option<String>,
    pub merged_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub merged_at: Option<OffsetDateTime>,
    pub delivery_url: Option<String>,
}

impl From<GitMergeRequestDAO> for GitMergeRequest {
    fn from(value: GitMergeRequestDAO) -> Self {
        Self {
            id: value.id,
            project_id: value.project_id,
            task_id: value.task_id,
            title: value.title,
            description: value.description,
            source_branch: value.source_branch,
            target_branch: value.target_branch,
            base_commit: value.base_commit,
            head_commit: value.head_commit,
            status: value.status,
            created_by: value.created_by,
            created_at: value.created_at,
            updated_at: value.updated_at,
            approved_by: value.approved_by,
            approved_at: value.approved_at,
            merge_commit: value.merge_commit,
            merged_by: value.merged_by,
            merged_at: value.merged_at,
            delivery_url: value.delivery_url,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitReviewSide {
    Base,
    Head,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitReviewAnchor {
    General,
    FileLine {
        path: String,
        line: u32,
        side: GitReviewSide,
        blob_sha: String,
    },
}

impl GitReviewAnchor {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::General => Ok(()),
            Self::FileLine {
                path,
                line,
                blob_sha,
                ..
            } => {
                if path.trim().is_empty() {
                    return Err("review anchor needs a file path".to_string());
                }
                if *line == 0 {
                    return Err("review anchor line starts at 1".to_string());
                }
                if blob_sha.trim().is_empty() {
                    return Err("review anchor needs a blob sha".to_string());
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitReviewThreadStatus {
    Open,
    Resolved,
    Outdated,
}

impl GitReviewThreadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Outdated => "outdated",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "resolved" => Some(Self::Resolved),
            "outdated" => Some(Self::Outdated),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitReviewThreadDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub merge_request_id: Uuid,
    /// MR head commit this thread was created against.
    pub anchor_commit: String,
    pub anchor: GitReviewAnchor,
    pub status: GitReviewThreadStatus,
    pub author_kind: String,
    pub author_id: Uuid,
    #[serde(default)]
    pub blocking: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default)]
    pub resolved_by: Option<Uuid>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resolved_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub resolution: Option<String>,
}

impl GitReviewThreadDAO {
    pub fn validate(&self) -> Result<(), String> {
        self.anchor.validate()?;
        if self.anchor_commit.trim().is_empty() {
            return Err("review thread needs an anchor commit".to_string());
        }
        if let Some(resolution) = &self.resolution {
            check_length("resolution", resolution, MAX_REVIEW_RESOLUTION)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitReviewCommentDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub merge_request_id: Uuid,
    pub thread_id: Uuid,
    pub author_kind: String,
    pub author_id: Uuid,
    pub body: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl GitReviewCommentDAO {
    pub fn validate(&self) -> Result<(), String> {
        if self.body.trim().is_empty() {
            return Err("review comment body is required".to_string());
        }
        check_length("review comment body", &self.body, MAX_REVIEW_COMMENT_BODY)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitReviewThread {
    #[serde(flatten)]
    pub thread: GitReviewThreadDAO,
    pub comments: Vec<GitReviewCommentDAO>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequestCheckDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub merge_request_id: Uuid,
    pub kind: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub summary: String,
    #[serde(default)]
    pub log: String,
    pub commit: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl GitMergeRequestCheckDAO {
    /// A check is evidence, not a log sink: every field carries a bound so one run cannot
    /// store more than the review of one commit can consume.
    pub fn validate(&self) -> Result<(), String> {
        if self.kind.trim().is_empty() {
            return Err("check kind is required".to_string());
        }
        if self.command.trim().is_empty() {
            return Err("check command is required".to_string());
        }
        if self.commit.trim().is_empty() {
            return Err("check commit is required".to_string());
        }
        check_length("check commit", &self.commit, MAX_GIT_REF)?;
        check_length("check command", &self.command, MAX_CHECK_COMMAND)?;
        check_length("check summary", &self.summary, MAX_CHECK_SUMMARY)?;
        check_length("check log", &self.log, MAX_CHECK_LOG)?;
        Ok(())
    }
}

/// Unified diff snapshot for one MR head. Foundry stores the patch as review
/// evidence until the Git gateway can compute it directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequestDiffDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub merge_request_id: Uuid,
    pub base_commit: String,
    pub head_commit: String,
    pub patch: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl GitMergeRequestDiffDAO {
    pub fn validate(&self) -> Result<(), String> {
        if self.base_commit.trim().is_empty() || self.head_commit.trim().is_empty() {
            return Err("diff base and head commits are required".to_string());
        }
        if self.patch.trim().is_empty() {
            return Err("diff patch is required".to_string());
        }
        check_length("diff patch", &self.patch, MAX_DIFF_PATCH)?;
        Ok(())
    }
}

/// One push/revision of a merge request. Revision 1 is the first head; every
/// head update appends the next number. Patches are stored when `set_diff`
/// runs for that head so any two revisions can be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequestRevisionDAO {
    pub id: Uuid,
    pub project_id: Uuid,
    pub merge_request_id: Uuid,
    pub revision: u32,
    pub base_commit: String,
    pub head_commit: String,
    #[serde(default)]
    pub patch: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeRequestDetail {
    pub merge_request: GitMergeRequest,
    pub threads: Vec<GitReviewThread>,
    pub checks: Vec<GitMergeRequestCheckDAO>,
    #[serde(default)]
    pub diff: Option<GitMergeRequestDiffDAO>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH
    }

    fn request() -> GitMergeRequestDAO {
        GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            task_id: Some(Uuid::now_v7()),
            title: "Fix login".to_string(),
            description: String::new(),
            source_branch: "code/task".to_string(),
            target_branch: "main".to_string(),
            base_commit: "aa".to_string(),
            head_commit: "bb".to_string(),
            status: GitMergeRequestStatus::Open,
            created_by: Uuid::now_v7(),
            created_at: now(),
            updated_at: now(),
            approved_by: None,
            approved_at: None,
            merge_commit: None,
            merged_by: None,
            merged_at: None,
            delivery_url: None,
        }
    }

    #[test]
    fn validates_a_merge_request() {
        assert!(request().validate().is_ok());
        let mut invalid = request();
        invalid.source_branch = invalid.target_branch.clone();
        assert!(invalid.validate().is_err());
        let mut invalid = request();
        invalid.head_commit.clear();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn validates_a_file_line_anchor() {
        let anchor = GitReviewAnchor::FileLine {
            path: "src/main.rs".to_string(),
            line: 12,
            side: GitReviewSide::Head,
            blob_sha: "cc".to_string(),
        };
        assert!(anchor.validate().is_ok());
        let invalid = GitReviewAnchor::FileLine {
            path: String::new(),
            line: 0,
            side: GitReviewSide::Head,
            blob_sha: String::new(),
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn validates_a_review_thread() {
        let thread = GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            merge_request_id: Uuid::now_v7(),
            anchor_commit: "bb".to_string(),
            anchor: GitReviewAnchor::General,
            status: GitReviewThreadStatus::Open,
            author_kind: "agent".to_string(),
            author_id: Uuid::now_v7(),
            blocking: false,
            created_at: now(),
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        };
        assert!(thread.validate().is_ok());
        let mut invalid = thread;
        invalid.anchor_commit.clear();
        assert!(invalid.validate().is_err());
    }

    /// Evidence text is bounded: a comment body, a check log and a diff patch are written
    /// verbatim by callers, so the model refuses one that is larger than a review can read.
    #[test]
    fn bounds_the_evidence_text_a_request_carries() {
        let mut comment = GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            merge_request_id: Uuid::now_v7(),
            thread_id: Uuid::now_v7(),
            author_kind: "agent".to_string(),
            author_id: Uuid::now_v7(),
            body: "a".repeat(MAX_REVIEW_COMMENT_BODY + 1),
            created_at: now(),
        };
        assert!(comment.validate().is_err());
        comment.body = "a".repeat(MAX_REVIEW_COMMENT_BODY);
        assert!(comment.validate().is_ok());

        let mut check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            merge_request_id: Uuid::now_v7(),
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: String::new(),
            log: "a".repeat(MAX_CHECK_LOG + 1),
            commit: "bb".to_string(),
            created_at: now(),
        };
        assert!(check.validate().is_err());
        check.log = "a".repeat(MAX_CHECK_LOG);
        assert!(check.validate().is_ok());

        let mut diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            merge_request_id: Uuid::now_v7(),
            base_commit: "aa".to_string(),
            head_commit: "bb".to_string(),
            patch: "a".repeat(MAX_DIFF_PATCH + 1),
            created_at: now(),
        };
        assert!(diff.validate().is_err());
        diff.patch = "a".repeat(MAX_DIFF_PATCH);
        assert!(diff.validate().is_ok());
    }
}
