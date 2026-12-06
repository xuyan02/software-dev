//! Issue commands, transitions and the console's issue forms.

use super::parse::*;
use super::text::*;

use fornax_app::{CommentIssue, CreateIssue, SetIssueSeverity, TransitionIssue};
use fornax_domain::{
    Actor, IssueClassification, IssueConfidence, IssueKind, IssuePool, IssueSeverity, IssueSource,
    IssueSourceKind, IssueStatus, IssueTriage,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct CreateIssueRequest {
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub kind: IssueKind,
    #[serde(default)]
    pub source: IssueSource,
    #[serde(default)]
    pub severity: Option<IssueSeverity>,
    #[serde(default)]
    pub area: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub affected_versions: Vec<String>,
    #[serde(default)]
    pub reproduction: Option<String>,
    #[serde(default)]
    pub expected: Option<String>,
    #[serde(default)]
    pub actual: Option<String>,
    #[serde(default)]
    pub pool: Option<IssuePool>,
    /// Account handle that owns the issue.
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub impact: Option<String>,
}

impl CreateIssueRequest {
    pub fn into_command(self, project_id: uuid::Uuid) -> CreateIssue {
        CreateIssue {
            project_id,
            title: self.title,
            description: self.description,
            kind: self.kind,
            source: self.source,
            severity: self.severity,
            area: self.area,
            labels: self.labels,
            environment: self.environment,
            affected_versions: self.affected_versions,
            reproduction: self.reproduction,
            expected: self.expected,
            actual: self.actual,
            pool: self.pool,
            assignee: self.assignee.map(assignee_actor),
            impact: self.impact,
        }
    }
}

/// The create inputs name an assignee by account handle and the aggregate stores an actor.
///
/// This only wraps the handle as the actor id (`Actor::Human.name` stays `None`); it does not
/// look the account up, so the display name is not carried - unlike `Account::actor()`, which
/// fills it in.
fn assignee_actor(handle: String) -> Actor {
    Actor::human(handle)
}

#[derive(Debug, Deserialize)]
pub struct CommentIssueRequest {
    pub body: String,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub expected_version: Option<u32>,
}

impl CommentIssueRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> CommentIssue {
        CommentIssue {
            project_id,
            id,
            actor,
            body: self.body,
            internal: self.internal,
            expected_version: self.expected_version,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct TransitionIssueRequest {
    pub to: IssueStatus,
    #[serde(default)]
    pub expected_version: Option<u32>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub duplicate_of: Option<uuid::Uuid>,
    #[serde(default)]
    pub pool: Option<IssuePool>,
}

impl TransitionIssueRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> TransitionIssue {
        TransitionIssue {
            project_id,
            id,
            actor,
            to: self.to,
            expected_version: self.expected_version,
            resolution: self.resolution,
            duplicate_of: self.duplicate_of,
            pool: self.pool,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct TriageIssueRequest {
    pub classification: IssueClassification,
    pub root_cause: String,
    pub confidence: IssueConfidence,
    pub decision: String,
    #[serde(default)]
    pub notes: Option<String>,
}

impl TriageIssueRequest {
    pub fn into_triage(self) -> IssueTriage {
        IssueTriage {
            classification: self.classification,
            root_cause: self.root_cause,
            confidence: self.confidence,
            decision: self.decision,
            notes: self.notes,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct IssueListQuery {
    /// Stored status (`open`, `pooled`, …) or the virtual `in_process`, which
    /// means "pooled and currently claimed by a task".
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kind: Option<IssueKind>,
    #[serde(default)]
    pub source: Option<IssueSourceKind>,
    #[serde(default)]
    pub assignee: Option<String>,
    /// Pool an issue waits in while it is `Pooled`, e.g.
    /// `?status=pooled&pool=development`.
    #[serde(default)]
    pub pool: Option<IssuePool>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    /// How many issues to return. Defaults to `DEFAULT_ISSUE_LIST_LIMIT` and is capped at
    /// `MAX_ISSUE_LIST_LIMIT` (`routes`): an unbounded list is one response sized by the
    /// project's whole history.
    #[serde(default)]
    pub limit: Option<u32>,
    /// How many matching issues to skip, for the pages after the first.
    #[serde(default)]
    pub offset: Option<u32>,
}

/// HTML form submission for creating an issue from the web console.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateIssueForm {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub source_kind: String,
    #[serde(default)]
    pub source_reference: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub area: String,
    #[serde(default)]
    pub labels: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub affected_versions: String,
    #[serde(default)]
    pub reproduction: String,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
    #[serde(default)]
    pub assignee: String,
    #[serde(default)]
    pub impact: String,
}

impl CreateIssueForm {
    pub fn values(&self) -> fornax_web::IssueFormValues {
        fornax_web::IssueFormValues {
            title: self.title.clone(),
            description: self.description.clone(),
            kind: default_if_empty(&self.kind, "feedback"),
            source_kind: default_if_empty(&self.source_kind, "internal"),
            source_reference: self.source_reference.clone(),
            severity: self.severity.clone(),
            area: self.area.clone(),
            labels: self.labels.clone(),
            environment: self.environment.clone(),
            affected_versions: self.affected_versions.clone(),
            reproduction: self.reproduction.clone(),
            expected: self.expected.clone(),
            actual: self.actual.clone(),
        }
    }

    pub fn into_command(self, project_id: uuid::Uuid) -> CreateIssue {
        CreateIssue {
            project_id,
            title: self.title.trim().to_string(),
            description: self.description.trim().to_string(),
            kind: parse_issue_kind(&self.kind),
            source: IssueSource {
                kind: parse_issue_source_kind(&self.source_kind),
                reference: optional_text(&self.source_reference),
            },
            severity: parse_issue_severity(&self.severity),
            area: optional_text(&self.area),
            labels: trimmed_nonempty_lines(&self.labels),
            environment: optional_text(&self.environment),
            affected_versions: trimmed_nonempty_lines(&self.affected_versions),
            reproduction: optional_text(&self.reproduction),
            expected: optional_text(&self.expected),
            actual: optional_text(&self.actual),
            pool: None,
            assignee: optional_text(&self.assignee).map(assignee_actor),
            impact: optional_text(&self.impact),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommentIssueForm {
    #[serde(default)]
    pub body: String,
    /// Checkboxes submit `on` when checked and are absent otherwise.
    #[serde(default)]
    pub internal: String,
}

impl CommentIssueForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> CommentIssue {
        CommentIssue {
            project_id,
            id,
            actor,
            body: self.body.trim().to_string(),
            internal: !self.internal.is_empty(),
            expected_version: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueTransitionForm {
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub duplicate_of: String,
    /// The pool a `pooled` transition goes into. The domain requires one
    /// (`IssueTransitionError::NotReady("a pool is required")`), and the form used to offer
    /// "在池中" without any way to name the pool: every such transition answered 422.
    #[serde(default)]
    pub pool: String,
}

impl IssueTransitionForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> Result<TransitionIssue, String> {
        let duplicate_of = optional_text(&self.duplicate_of)
            .map(|value| value.parse::<uuid::Uuid>())
            .transpose()
            .map_err(|_| "重复的目标议题 ID 不是合法 UUID".to_string())?;
        let pool = match optional_text(&self.pool) {
            Some(value) => {
                Some(IssuePool::parse(&value).ok_or_else(|| format!("未知的工作池 {value}"))?)
            }
            None => None,
        };
        Ok(TransitionIssue {
            project_id,
            id,
            actor,
            to: parse_issue_status(&self.to),
            expected_version: None,
            resolution: optional_text(&self.resolution),
            duplicate_of,
            pool,
        })
    }
}

/// HTML form submission for changing an Issue's severity from its page.
#[derive(Debug, Clone, Deserialize)]
pub struct SetIssueSeverityForm {
    #[serde(default)]
    pub severity: String,
    /// The version the page rendered. Submitting a stale form is a conflict
    /// instead of silently overwriting a newer edit.
    #[serde(default)]
    pub expected_version: Option<u32>,
}

impl SetIssueSeverityForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> Result<SetIssueSeverity, String> {
        let severity = match self.severity.trim() {
            "" => None,
            value => {
                Some(parse_issue_severity(value).ok_or_else(|| format!("未知的严重度 {value}"))?)
            }
        };
        Ok(SetIssueSeverity {
            project_id,
            id,
            actor,
            severity,
            expected_version: self.expected_version,
        })
    }
}
