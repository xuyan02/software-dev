use crate::Actor;
use crate::state_machine::StateMachine;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// What kind of thing an issue is.
///
/// Intake is deliberately cheap: the reporter picks the closest kind when the
/// issue is created. `Issue` stays the discussion object; it is not a
/// requirement, a task or a defect record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    #[default]
    Feedback,
    Bug,
    Question,
    Idea,
    TaskRequest,
    Incident,
}

impl IssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feedback => "feedback",
            Self::Bug => "bug",
            Self::Question => "question",
            Self::Idea => "idea",
            Self::TaskRequest => "task_request",
            Self::Incident => "incident",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "feedback" => Some(Self::Feedback),
            "bug" => Some(Self::Bug),
            "question" => Some(Self::Question),
            "idea" => Some(Self::Idea),
            "task_request" => Some(Self::TaskRequest),
            "incident" => Some(Self::Incident),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    /// Reported, not yet acted on.
    Open,
    /// Triaged and waiting in a work pool.
    Pooled,
    /// Work is underway.
    InProgress,
    /// Delivered, awaiting confirmation.
    Resolved,
    /// Confirmed done.
    Closed,
    /// Deliberately not acted on.
    Rejected,
    /// Same as another issue.
    Duplicate,
}

impl IssueStatus {
    pub fn allowed_transitions(self) -> &'static [IssueStatus] {
        use IssueStatus::*;
        match self {
            Open => &[Pooled, InProgress, Resolved, Rejected, Duplicate],
            // Closing from Pooled/InProgress is the verifier's path: it checks the
            // merged branch and disposes of the Issue without a separate human
            // confirmation step.
            Pooled => &[
                Pooled, InProgress, Open, Resolved, Closed, Rejected, Duplicate,
            ],
            InProgress => &[Pooled, Resolved, Closed, Rejected],
            Resolved => &[Closed, InProgress],
            Closed => &[Open],
            Rejected => &[Open],
            Duplicate => &[Open],
        }
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        self.allowed_transitions().contains(&next)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Pooled => "pooled",
            Self::InProgress => "in_progress",
            Self::Resolved => "resolved",
            Self::Closed => "closed",
            Self::Rejected => "rejected",
            Self::Duplicate => "duplicate",
        }
    }
}

impl StateMachine for IssueStatus {
    fn can_transition_to(self, next: Self) -> bool {
        self.allowed_transitions().contains(&next)
    }
}

/// Pools an issue can wait in.
///
/// Every pool listed here has exactly one consumer: the long-lived iteration task
/// `services/control-plane/src/main.rs` keeps for it (`ITERATIONS`). The `design` pool used to
/// sit between architecture and detailed design; 0069 retired the iteration that read it and
/// moved the queued rows, but left the value writable, so an issue queued there had no owner and
/// was never picked up again. 0085 rewrites the remaining rows and the variant is gone: a value
/// nobody consumes cannot be set again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssuePool {
    ArchitectureDesign,
    DetailedDesign,
    Development,
    Interaction,
    Requirements,
    Tests,
    /// `ui_design` is the name this pool had before the rename in migration 0071. The alias
    /// keeps an aggregate snapshot written by an older version readable even when the row was
    /// not rewritten (the migration handles the rows; the alias covers anything still carrying
    /// the old spelling).
    #[serde(alias = "ui_design")]
    Visual,
}

impl IssuePool {
    /// Every pool, in the order an issue moves through a project.
    pub const ALL: &'static [IssuePool] = &[
        Self::Requirements,
        Self::ArchitectureDesign,
        Self::DetailedDesign,
        Self::Interaction,
        Self::Visual,
        Self::Development,
        Self::Tests,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ArchitectureDesign => "architecture_design",
            Self::DetailedDesign => "detailed_design",
            Self::Development => "development",
            Self::Interaction => "interaction",
            Self::Requirements => "requirements",
            Self::Tests => "tests",
            Self::Visual => "visual",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "architecture_design" => Some(Self::ArchitectureDesign),
            "detailed_design" => Some(Self::DetailedDesign),
            "development" => Some(Self::Development),
            "interaction" => Some(Self::Interaction),
            "requirements" => Some(Self::Requirements),
            "tests" => Some(Self::Tests),
            "visual" | "ui_design" => Some(Self::Visual),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    S1,
    S2,
    S3,
    S4,
}

impl IssueSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::S1 => "s1",
            Self::S2 => "s2",
            Self::S3 => "s3",
            Self::S4 => "s4",
        }
    }

    /// The human-readable form consoles and agent tool output show.
    ///
    /// The code alone does not say the direction: S1 is the most severe and
    /// S4 the least, so a reader who sees only `s2` cannot tell whether a
    /// larger number is worse.
    pub fn label(self) -> &'static str {
        match self {
            Self::S1 => "S1 · 致命",
            Self::S2 => "S2 · 严重",
            Self::S3 => "S3 · 一般",
            Self::S4 => "S4 · 轻微",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IssueSourceKind {
    #[default]
    Internal,
    Customer,
    Support,
    Monitoring,
    Analytics,
    Incident,
    Other,
}

impl IssueSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Customer => "customer",
            Self::Support => "support",
            Self::Monitoring => "monitoring",
            Self::Analytics => "analytics",
            Self::Incident => "incident",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IssueSource {
    pub kind: IssueSourceKind,
    /// Free-form pointer: a ticket id, alert URL, customer name, commit.
    #[serde(default)]
    pub reference: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: Uuid,
    pub author: Actor,
    pub body: String,
    /// Internal notes are hidden from external reporters.
    #[serde(default)]
    pub internal: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueStatusChange {
    pub from: IssueStatus,
    pub to: IssueStatus,
    pub actor: Actor,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("issue validation failed: {}", .0.join("; "))]
pub struct IssueValidationError(pub Vec<String>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IssueTransitionError {
    #[error("invalid issue transition from {from:?} to {to:?}")]
    Invalid { from: IssueStatus, to: IssueStatus },
    #[error("issue not ready: {0}")]
    NotReady(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransitionEvidence {
    /// Required for Resolved and Rejected; becomes the resolution record.
    pub resolution: Option<String>,
    /// Required for Duplicate.
    pub duplicate_of: Option<Uuid>,
    /// Required for Pooled; the pool the Issue waits in.
    pub pool: Option<IssuePool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueClassification {
    CodeDefect,
    DesignDefect,
    RequirementDefect,
    TestDefect,
    NotAProblem,
    Duplicate,
    NeedsInfo,
    Enhancement,
    Incident,
}

impl IssueClassification {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CodeDefect => "code_defect",
            Self::DesignDefect => "design_defect",
            Self::RequirementDefect => "requirement_defect",
            Self::TestDefect => "test_defect",
            Self::NotAProblem => "not_a_problem",
            Self::Duplicate => "duplicate",
            Self::NeedsInfo => "needs_info",
            Self::Enhancement => "enhancement",
            Self::Incident => "incident",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueConfidence {
    High,
    Medium,
    Low,
}

impl IssueConfidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueTriage {
    pub classification: IssueClassification,
    pub root_cause: String,
    pub confidence: IssueConfidence,
    pub decision: String,
    #[serde(default)]
    pub notes: Option<String>,
}

impl IssueTriage {
    pub fn validate(&self) -> Result<(), IssueValidationError> {
        let mut errors = Vec::new();
        if self.root_cause.trim().is_empty() {
            errors.push("triage root cause is required".to_string());
        }
        if self.decision.trim().is_empty() {
            errors.push("triage decision is required".to_string());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(IssueValidationError(errors))
        }
    }
}

/// A discussion object in problem space: something happened, someone wants
/// something, or something needs an answer.
///
/// An issue is not a requirement. Work starts when it transitions to
/// `InProgress`, optionally through a task created alongside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    pub description: String,
    pub kind: IssueKind,
    pub status: IssueStatus,
    /// The work pool an Issue waits in while `status` is `Pooled`.
    #[serde(default)]
    pub pool: Option<IssuePool>,
    pub source: IssueSource,
    pub reporter: Actor,
    #[serde(default)]
    pub assignee: Option<Actor>,
    #[serde(default)]
    pub severity: Option<IssueSeverity>,
    #[serde(default)]
    pub impact: Option<String>,
    #[serde(default)]
    pub area: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub triage: Option<IssueTriage>,
    // Bug-specific fields. Present only when relevant.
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
    pub duplicate_of: Option<Uuid>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub comments: Vec<IssueComment>,
    #[serde(default)]
    pub history: Vec<IssueStatusChange>,
    pub version: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl Issue {
    pub fn new(
        project_id: Uuid,
        title: impl Into<String>,
        description: impl Into<String>,
        kind: IssueKind,
        source: IssueSource,
        reporter: Actor,
    ) -> Result<Self, IssueValidationError> {
        let now = OffsetDateTime::now_utc();
        let issue = Self {
            id: Uuid::now_v7(),
            project_id,
            title: title.into(),
            description: description.into(),
            kind,
            status: IssueStatus::Open,
            pool: None,
            source,
            reporter,
            assignee: None,
            severity: None,
            impact: None,
            area: None,
            labels: Vec::new(),
            triage: None,
            environment: None,
            affected_versions: Vec::new(),
            reproduction: None,
            expected: None,
            actual: None,
            duplicate_of: None,
            resolution: None,
            comments: Vec::new(),
            history: Vec::new(),
            version: 1,
            created_at: now,
            updated_at: now,
        };
        issue.validate()?;
        Ok(issue)
    }

    /// The JSON form the HTTP API and the MCP tools return.
    ///
    /// It carries `severity_label` next to the stored `severity` code: the code
    /// alone (`s1`..`s4`) does not say whether a larger number is worse, and
    /// agents read this JSON rather than the console.
    pub fn to_wire_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        value["severity_label"] = self
            .severity
            .map(|severity| serde_json::Value::String(severity.label().to_string()))
            .unwrap_or(serde_json::Value::Null);
        Ok(value)
    }

    pub fn validate(&self) -> Result<(), IssueValidationError> {
        let mut errors = Vec::new();
        if self.project_id.is_nil() {
            errors.push("project is required".to_string());
        }
        if self.title.trim().is_empty() {
            errors.push("title is required".to_string());
        }
        if self.description.trim().is_empty() {
            errors.push("description is required".to_string());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(IssueValidationError(errors))
        }
    }

    pub fn comment(
        &mut self,
        author: Actor,
        body: impl Into<String>,
        internal: bool,
    ) -> Result<(), IssueTransitionError> {
        let body = body.into();
        if body.trim().is_empty() {
            return Err(IssueTransitionError::NotReady(
                "comment body is required".to_string(),
            ));
        }
        self.comments.push(IssueComment {
            id: Uuid::now_v7(),
            author,
            body,
            internal,
            created_at: OffsetDateTime::now_utc(),
        });
        self.touch();
        Ok(())
    }

    pub fn transition_to(
        &mut self,
        next: IssueStatus,
        actor: &Actor,
        evidence: TransitionEvidence,
    ) -> Result<(), IssueTransitionError> {
        if !self.status.can_transition_to(next) {
            return Err(IssueTransitionError::Invalid {
                from: self.status,
                to: next,
            });
        }

        let resolution = evidence.resolution.map(|text| text.trim().to_string());
        match next {
            IssueStatus::Resolved | IssueStatus::Rejected => {
                if resolution.as_deref().is_none_or(str::is_empty) {
                    return Err(IssueTransitionError::NotReady(
                        "a resolution note is required".to_string(),
                    ));
                }
            }
            IssueStatus::Duplicate => match evidence.duplicate_of {
                None => {
                    return Err(IssueTransitionError::NotReady(
                        "duplicate_of is required".to_string(),
                    ));
                }
                // The value used to be stored unchecked: `duplicate_of = <self>` produced a
                // duplicate that points at itself (a self loop for anything that groups by
                // `duplicate_of`), and a foreign key violation on a missing target surfaced as
                // a 500 from the postgres adapter instead of a rejected transition. The
                // aggregate can decide both here.
                Some(target) if target == self.id => {
                    return Err(IssueTransitionError::NotReady(
                        "duplicate_of must name another issue".to_string(),
                    ));
                }
                Some(_) => {}
            },
            IssueStatus::Pooled => {
                if evidence.pool.is_none() {
                    return Err(IssueTransitionError::NotReady(
                        "a pool is required".to_string(),
                    ));
                }
            }
            IssueStatus::Closed => {
                if self.resolution.is_none() {
                    return Err(IssueTransitionError::NotReady(
                        "an issue can only be closed after resolution".to_string(),
                    ));
                }
            }
            _ => {}
        }

        let from = self.status;
        match next {
            IssueStatus::Pooled => {
                self.pool = evidence.pool;
            }
            IssueStatus::Resolved | IssueStatus::Rejected => {
                self.resolution = resolution.clone();
                self.pool = None;
            }
            IssueStatus::Duplicate => {
                self.duplicate_of = evidence.duplicate_of;
                self.pool = None;
            }
            IssueStatus::Open => {
                self.resolution = None;
                self.duplicate_of = None;
                self.pool = None;
            }
            IssueStatus::InProgress | IssueStatus::Closed => {
                self.pool = None;
            }
        }

        self.status = next;
        self.history.push(IssueStatusChange {
            from,
            to: next,
            actor: actor.clone(),
            note: resolution,
            at: OffsetDateTime::now_utc(),
        });
        self.touch();
        Ok(())
    }

    /// Record triage on the issue.
    ///
    /// `version`/`updated_at` and the triage validation belong to the aggregate: callers that
    /// wrote the field themselves had to copy `touch` by hand, so this is the only way a
    /// triage becomes part of the issue.
    pub fn set_triage(&mut self, triage: IssueTriage) -> Result<(), IssueValidationError> {
        triage.validate()?;
        self.triage = Some(triage);
        self.touch();
        Ok(())
    }

    /// Change the severity after intake.
    ///
    /// A bug must keep a severity: clearing it is refused for the same reason
    /// creation requires one. Every other kind may have none.
    pub fn set_severity(
        &mut self,
        severity: Option<IssueSeverity>,
    ) -> Result<(), IssueValidationError> {
        if severity.is_none() && self.kind == IssueKind::Bug {
            return Err(IssueValidationError(vec![
                "bug issues require a severity".to_string(),
            ]));
        }
        self.severity = severity;
        self.touch();
        Ok(())
    }

    fn touch(&mut self) {
        self.version = self.version.saturating_add(1);
        self.updated_at = OffsetDateTime::now_utc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue() -> Issue {
        Issue::new(
            Uuid::now_v7(),
            "部分退款失败",
            "申请 30 元退款时返回 500",
            IssueKind::Bug,
            IssueSource {
                kind: IssueSourceKind::Support,
                reference: Some("TICKET-42".to_string()),
            },
            Actor::human("support-1"),
        )
        .unwrap()
    }

    /// The API and MCP tools return `severity_label` next to the code: `s2`
    /// alone does not say whether a larger number is more or less severe.
    #[test]
    fn the_wire_form_carries_a_readable_severity_label() {
        let mut issue = issue();
        issue.severity = Some(IssueSeverity::S2);
        let value = issue.to_wire_value().unwrap();
        assert_eq!(value["severity"], "s2");
        assert_eq!(value["severity_label"], "S2 · 严重");

        issue.severity = None;
        let value = issue.to_wire_value().unwrap();
        assert!(value["severity_label"].is_null());
    }

    /// Severity is editable after intake, but a bug cannot lose it: that is
    /// the same rule creation applies, and a refused write leaves the version
    /// alone so a stale page is not forced to reload.
    #[test]
    fn severity_can_change_but_a_bug_cannot_lose_it() {
        let mut issue = issue();
        issue.set_severity(Some(IssueSeverity::S3)).unwrap();
        assert_eq!(issue.severity, Some(IssueSeverity::S3));

        let version = issue.version;
        assert!(issue.set_severity(None).is_err());
        assert_eq!(issue.severity, Some(IssueSeverity::S3));
        assert_eq!(issue.version, version);

        issue.kind = IssueKind::Feedback;
        issue.set_severity(None).unwrap();
        assert_eq!(issue.severity, None);
    }

    /// The verifier closes an Issue whose task just merged, while it is still
    /// `pooled`; an untriaged `open` Issue cannot skip the pool.
    #[test]
    fn an_issue_can_be_closed_from_pooled_or_in_progress() {
        assert!(IssueStatus::Pooled.can_transition_to(IssueStatus::Closed));
        assert!(IssueStatus::InProgress.can_transition_to(IssueStatus::Closed));
        assert!(!IssueStatus::Open.can_transition_to(IssueStatus::Closed));
    }

    #[test]
    fn issue_pools_round_trip() {
        for pool in [
            IssuePool::Requirements,
            IssuePool::Interaction,
            IssuePool::ArchitectureDesign,
            IssuePool::DetailedDesign,
            IssuePool::Development,
            IssuePool::Tests,
            IssuePool::Visual,
        ] {
            assert_eq!(IssuePool::parse(pool.as_str()), Some(pool));
        }
    }

    #[test]
    fn new_issue_is_open() {
        let issue = issue();
        assert_eq!(issue.status, IssueStatus::Open);
        assert_eq!(issue.version, 1);
    }

    #[test]
    fn pooled_requires_a_pool_and_clears_on_progress() {
        let mut issue = issue();
        let error = issue
            .transition_to(
                IssueStatus::Pooled,
                &Actor::human("triager"),
                TransitionEvidence::default(),
            )
            .expect_err("pooled without a pool must fail");
        assert!(matches!(error, IssueTransitionError::NotReady(_)));

        issue
            .transition_to(
                IssueStatus::Pooled,
                &Actor::human("triager"),
                TransitionEvidence {
                    pool: Some(IssuePool::Interaction),
                    ..TransitionEvidence::default()
                },
            )
            .expect("open -> pooled");
        assert_eq!(issue.status, IssueStatus::Pooled);
        assert_eq!(issue.pool, Some(IssuePool::Interaction));

        issue
            .transition_to(
                IssueStatus::InProgress,
                &Actor::agent("designer", "designer"),
                TransitionEvidence::default(),
            )
            .expect("pooled -> in_progress");
        assert_eq!(issue.status, IssueStatus::InProgress);
        assert!(issue.pool.is_none());
    }

    #[test]
    fn open_can_start_work() {
        let mut issue = issue();
        issue
            .transition_to(
                IssueStatus::InProgress,
                &Actor::human("pm"),
                TransitionEvidence::default(),
            )
            .expect("open -> in_progress");
        assert_eq!(issue.status, IssueStatus::InProgress);
        assert_eq!(issue.version, 2);
    }

    #[test]
    fn resolve_requires_resolution_note() {
        let mut issue = issue();
        issue
            .transition_to(
                IssueStatus::InProgress,
                &Actor::agent("fixer", "developer"),
                TransitionEvidence::default(),
            )
            .expect("open -> in_progress is allowed without evidence");
        assert_eq!(issue.status, IssueStatus::InProgress);

        let error = issue
            .transition_to(
                IssueStatus::Resolved,
                &Actor::agent("fixer", "developer"),
                TransitionEvidence::default(),
            )
            .expect_err("resolve without a note must fail");
        assert!(matches!(error, IssueTransitionError::NotReady(_)));
    }

    #[test]
    fn duplicate_requires_target() {
        let mut issue = issue();
        let error = issue
            .transition_to(
                IssueStatus::Duplicate,
                &Actor::human("pm"),
                TransitionEvidence::default(),
            )
            .expect_err("duplicate without target must fail");
        assert!(matches!(error, IssueTransitionError::NotReady(_)));
    }

    #[test]
    fn closed_issue_can_be_reopened() {
        let mut issue = issue();
        issue
            .transition_to(
                IssueStatus::InProgress,
                &Actor::human("dev"),
                TransitionEvidence::default(),
            )
            .unwrap();
        issue
            .transition_to(
                IssueStatus::Resolved,
                &Actor::human("dev"),
                TransitionEvidence {
                    resolution: Some("fixed".to_string()),
                    duplicate_of: None,
                    pool: None,
                },
            )
            .unwrap();
        issue
            .transition_to(
                IssueStatus::Closed,
                &Actor::human("pm"),
                TransitionEvidence::default(),
            )
            .unwrap();
        issue
            .transition_to(
                IssueStatus::Open,
                &Actor::human("pm"),
                TransitionEvidence::default(),
            )
            .unwrap();
        assert_eq!(issue.status, IssueStatus::Open);
        assert!(issue.resolution.is_none());
    }
}
