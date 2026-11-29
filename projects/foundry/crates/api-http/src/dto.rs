use foundry_app::{
    AddProjectMemberByHandle, CommentIssue, ConvertIssueToTask, CreateAccount, CreateIssue,
    CreateProject, CreateWorkflow, DisposeIssue, RenameWorkflow, SaveWorkflowDraft,
    SetMemberIdentity, SetProjectMemberRole, TaskFilter, TransitionIssue, UpdateAccount,
    UpdateProject, WorkflowScope,
};
use foundry_domain::{
    AccountKind, AccountRole, AccountStatus, Actor, CapsuleProfile, IssueClassification,
    IssueConclusion, IssueConfidence, IssueKind, IssuePool, IssueSeverity, IssueSource,
    IssueSourceKind, IssueStatus, IssueTriage, ProjectRole, ProjectStatus, RoleKey, StageKey,
    TaskDispatchState, TaskState, WorkflowBody, WorkflowId, WorkflowVersionRef,
};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct NewInspectionForm {
    pub kind: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateInspectionRequest {
    /// style, logic, cohesion, consistency or design.
    pub kind: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateTriggerRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub workflow_id: String,
    #[serde(default)]
    pub input: serde_json::Value,
    pub schedule: String,
    #[serde(default)]
    pub title_template: Option<String>,
    #[serde(default)]
    pub description_template: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTriggerRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub title_template: Option<String>,
    #[serde(default)]
    pub description_template: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct NewTriggerForm {
    pub name: String,
    pub workflow_id: String,
    pub schedule: String,
    #[serde(default)]
    pub scope: String,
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
pub struct LoginRequest {
    pub handle: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: time::OffsetDateTime,
    pub account: foundry_domain::Account,
}

#[derive(Debug, Deserialize, Default)]
pub struct LoginQuery {
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct LoginForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub next: String,
}

/// Step one of first-run setup: sign in with the initial identity configured in
/// the config file. This identity is only an authorization gate; it is never
/// stored as an account.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SetupLoginForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub password: String,
}

/// Step two of first-run setup: the operator creates the real administrator
/// account after the initial identity has been verified.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SetupAdminForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub confirm_password: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SelectProjectForm {
    #[serde(default)]
    pub project: String,
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateAccountRequest {
    pub handle: String,
    pub display_name: String,
    #[serde(default)]
    pub kind: AccountKind,
    #[serde(default)]
    pub role: AccountRole,
    #[serde(default)]
    pub email: Option<String>,
    pub password: String,
}

impl CreateAccountRequest {
    pub fn into_command(self) -> CreateAccount {
        CreateAccount {
            handle: self.handle,
            display_name: self.display_name,
            kind: self.kind,
            role: self.role,
            email: self.email,
            password: self.password,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateAccountRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub email: Option<Option<String>>,
    #[serde(default)]
    pub role: Option<AccountRole>,
    #[serde(default)]
    pub status: Option<AccountStatus>,
    #[serde(default)]
    pub new_password: Option<String>,
}

impl UpdateAccountRequest {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateAccount {
        UpdateAccount {
            id,
            display_name: self.display_name,
            email: self.email,
            role: self.role,
            status: self.status,
            new_password: self.new_password,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct NewAccountForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub password: String,
}

impl NewAccountForm {
    pub fn into_command(self) -> CreateAccount {
        CreateAccount {
            handle: self.handle.trim().to_string(),
            display_name: self.display_name.trim().to_string(),
            kind: parse_account_kind(&self.kind),
            role: parse_account_role(&self.role),
            email: optional_text(&self.email),
            password: self.password,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AccountUpdateForm {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub new_password: String,
}

impl AccountUpdateForm {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateAccount {
        UpdateAccount {
            id,
            display_name: (!self.display_name.trim().is_empty())
                .then(|| self.display_name.trim().to_string()),
            email: Some(optional_text(&self.email)),
            role: Some(parse_account_role(&self.role)),
            status: Some(parse_account_status(&self.status)),
            new_password: optional_text(&self.new_password),
        }
    }
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Git repository this project works on. Required.
    pub git_repository: String,
    #[serde(default)]
    pub git_branch: Option<String>,
    pub root_workflow_id: String,
}

impl CreateProjectRequest {
    pub fn into_command(self) -> CreateProject {
        CreateProject {
            name: self.name,
            description: self.description,
            git_repository: self.git_repository.trim().to_string(),
            git_branch: self.git_branch,
            root_workflow_id: WorkflowId::new(self.root_workflow_id),
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateProjectRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub status: Option<ProjectStatus>,
    #[serde(default)]
    pub skip_human_review: Option<bool>,
    #[serde(default)]
    pub test_capsule: Option<CapsuleProfile>,
}

impl UpdateProjectRequest {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateProject {
        UpdateProject {
            id,
            name: self.name,
            description: self.description,
            git_branch: self.git_branch,
            status: self.status,
            skip_human_review: self.skip_human_review,
            test_capsule: self.test_capsule,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AddMemberRequest {
    pub handle: String,
    pub role: ProjectRole,
}

impl AddMemberRequest {
    pub fn into_command(self, project_id: uuid::Uuid) -> AddProjectMemberByHandle {
        AddProjectMemberByHandle {
            project_id,
            handle: self.handle,
            role: self.role,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SetMemberRoleRequest {
    pub role: ProjectRole,
}

impl SetMemberRoleRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        account_id: uuid::Uuid,
    ) -> SetProjectMemberRole {
        SetProjectMemberRole {
            project_id,
            account_id,
            role: self.role,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SetMemberIdentityRequest {
    pub enabled: bool,
}
impl SetMemberIdentityRequest {
    pub fn into_command(self, project_id: uuid::Uuid, identity: String) -> SetMemberIdentity {
        SetMemberIdentity {
            project_id,
            identity,
            enabled: self.enabled,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct NewProjectForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub git_repository: String,
    #[serde(default)]
    pub git_branch: String,
    #[serde(default)]
    pub root_workflow_id: String,
}

impl NewProjectForm {
    pub fn into_command(self) -> CreateProject {
        CreateProject {
            name: self.name.trim().to_string(),
            description: optional_text(&self.description),
            git_repository: self.git_repository.trim().to_string(),
            git_branch: optional_text(&self.git_branch),
            root_workflow_id: WorkflowId::new(self.root_workflow_id.trim()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProjectUpdateForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub git_branch: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub skip_human_review: bool,
    #[serde(default)]
    pub test_capsule: String,
}

impl ProjectUpdateForm {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateProject {
        UpdateProject {
            id,
            name: (!self.name.trim().is_empty()).then(|| self.name.trim().to_string()),
            description: Some(optional_text(&self.description)),
            git_branch: optional_text(&self.git_branch),
            status: if self.status.is_empty() {
                None
            } else {
                Some(parse_project_status(&self.status))
            },
            skip_human_review: Some(self.skip_human_review),
            test_capsule: self.test_capsule.trim().parse().ok(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AddMemberForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub role: String,
}

impl AddMemberForm {
    pub fn into_command(self, project_id: uuid::Uuid) -> AddProjectMemberByHandle {
        AddProjectMemberByHandle {
            project_id,
            handle: self.handle.trim().to_string(),
            role: parse_project_role(&self.role),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct MemberRoleForm {
    #[serde(default)]
    pub role: String,
}

impl MemberRoleForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        account_id: uuid::Uuid,
    ) -> SetProjectMemberRole {
        SetProjectMemberRole {
            project_id,
            account_id,
            role: parse_project_role(&self.role),
        }
    }
}

fn lines(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn optional_text(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

// ---------------------------------------------------------------------------
// Issues
// ---------------------------------------------------------------------------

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
        }
    }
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
    pub pool: Option<foundry_domain::IssuePool>,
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

/// Writes or replaces the disposition conclusion of an open issue.
#[derive(Debug, Deserialize)]
pub struct DisposeIssueRequest {
    pub conclusion: IssueConclusion,
    pub reason: String,
    #[serde(default)]
    pub duplicate_of: Option<uuid::Uuid>,
    #[serde(default)]
    pub expected_version: Option<u32>,
}

impl DisposeIssueRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> DisposeIssue {
        DisposeIssue {
            project_id,
            id,
            actor,
            conclusion: self.conclusion,
            reason: self.reason,
            duplicate_of: self.duplicate_of,
            expected_version: self.expected_version,
        }
    }
}

/// Turns a disposed issue into a task of the project.
#[derive(Debug, Deserialize)]
pub struct ConvertIssueToTaskRequest {
    /// Published workflow the new task runs.
    pub workflow: String,
    #[serde(default)]
    pub expected_version: Option<u32>,
}

impl ConvertIssueToTaskRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
        actor_account_id: uuid::Uuid,
        parent_task_id: uuid::Uuid,
    ) -> ConvertIssueToTask {
        ConvertIssueToTask {
            project_id,
            id,
            actor,
            actor_account_id,
            parent_task_id,
            workflow: self.workflow,
            expected_version: self.expected_version,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct IssueListQuery {
    #[serde(default)]
    pub status: Option<IssueStatus>,
    #[serde(default)]
    pub kind: Option<IssueKind>,
    #[serde(default)]
    pub source: Option<IssueSourceKind>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
}

/// HTML form submission for creating an issue from the web console.
#[derive(Debug, Clone, Deserialize)]
pub struct NewIssueForm {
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
}

impl NewIssueForm {
    pub fn values(&self) -> foundry_web::IssueFormValues {
        foundry_web::IssueFormValues {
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
            labels: lines(&self.labels),
            environment: optional_text(&self.environment),
            affected_versions: lines(&self.affected_versions),
            reproduction: optional_text(&self.reproduction),
            expected: optional_text(&self.expected),
            actual: optional_text(&self.actual),
            pool: None,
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
        Ok(TransitionIssue {
            project_id,
            id,
            actor,
            to: parse_issue_status(&self.to),
            expected_version: None,
            resolution: optional_text(&self.resolution),
            duplicate_of,
            pool: None,
        })
    }
}

/// Console form that writes or replaces the disposition conclusion.
#[derive(Debug, Deserialize)]
pub struct IssueDispositionForm {
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub duplicate_of: String,
}

impl IssueDispositionForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
    ) -> Result<DisposeIssue, String> {
        let conclusion = IssueConclusion::parse(self.conclusion.trim())
            .ok_or_else(|| "未知的处置结论".to_string())?;
        let duplicate_of = optional_text(&self.duplicate_of)
            .map(|value| value.parse::<uuid::Uuid>())
            .transpose()
            .map_err(|_| "重复的目标议题 ID 不是合法 UUID".to_string())?;
        Ok(DisposeIssue {
            project_id,
            id,
            actor,
            conclusion,
            reason: self.reason,
            duplicate_of,
            expected_version: None,
        })
    }
}

/// Console form that turns a disposed issue into a task.
#[derive(Debug, Deserialize)]
pub struct IssueConversionForm {
    #[serde(default)]
    pub workflow: String,
}

impl IssueConversionForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        id: uuid::Uuid,
        actor: Actor,
        actor_account_id: uuid::Uuid,
        parent_task_id: uuid::Uuid,
    ) -> Result<ConvertIssueToTask, String> {
        let workflow = self.workflow.trim().to_string();
        if workflow.is_empty() {
            return Err("请填写任务所用的流程定义".to_string());
        }
        Ok(ConvertIssueToTask {
            project_id,
            id,
            actor,
            actor_account_id,
            parent_task_id,
            workflow,
            expected_version: None,
        })
    }
}

fn default_if_empty(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

pub fn parse_account_kind(value: &str) -> AccountKind {
    match value {
        "agent" => AccountKind::Agent,
        _ => AccountKind::Human,
    }
}

pub fn parse_account_role(value: &str) -> AccountRole {
    match value {
        "admin" => AccountRole::Admin,
        _ => AccountRole::Member,
    }
}

pub fn parse_account_status(value: &str) -> AccountStatus {
    match value {
        "suspended" => AccountStatus::Suspended,
        _ => AccountStatus::Active,
    }
}

pub fn parse_project_role(value: &str) -> ProjectRole {
    match value {
        "viewer" => ProjectRole::Viewer,
        "maintainer" => ProjectRole::Maintainer,
        "owner" => ProjectRole::Owner,
        _ => ProjectRole::Member,
    }
}

pub fn parse_project_status(value: &str) -> ProjectStatus {
    match value {
        "archived" => ProjectStatus::Archived,
        _ => ProjectStatus::Active,
    }
}

pub fn parse_issue_kind(value: &str) -> IssueKind {
    match value {
        "bug" => IssueKind::Bug,
        "question" => IssueKind::Question,
        "idea" => IssueKind::Idea,
        "task_request" => IssueKind::TaskRequest,
        "incident" => IssueKind::Incident,
        _ => IssueKind::Feedback,
    }
}

pub fn parse_issue_source_kind(value: &str) -> IssueSourceKind {
    match value {
        "customer" => IssueSourceKind::Customer,
        "support" => IssueSourceKind::Support,
        "monitoring" => IssueSourceKind::Monitoring,
        "analytics" => IssueSourceKind::Analytics,
        "incident" => IssueSourceKind::Incident,
        "other" => IssueSourceKind::Other,
        _ => IssueSourceKind::Internal,
    }
}

pub fn parse_issue_severity(value: &str) -> Option<IssueSeverity> {
    match value {
        "s1" => Some(IssueSeverity::S1),
        "s2" => Some(IssueSeverity::S2),
        "s3" => Some(IssueSeverity::S3),
        "s4" => Some(IssueSeverity::S4),
        _ => None,
    }
}

pub fn parse_issue_status(value: &str) -> IssueStatus {
    match value {
        "pooled" => IssueStatus::Pooled,
        "in_progress" => IssueStatus::InProgress,
        "resolved" => IssueStatus::Resolved,
        "closed" => IssueStatus::Closed,
        "rejected" => IssueStatus::Rejected,
        "duplicate" => IssueStatus::Duplicate,
        _ => IssueStatus::Open,
    }
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TaskListQuery {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub dispatch_state: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub active_actor: Option<uuid::Uuid>,
    #[serde(default)]
    pub parent_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

impl TaskListQuery {
    pub fn into_filter(self) -> Result<TaskFilter, String> {
        let parse = |value: Option<&str>| -> Result<Option<TaskState>, String> {
            value.map(str::parse).transpose()
        };
        let state = parse(self.state.as_deref())?;
        let dispatch_state = self
            .dispatch_state
            .as_deref()
            .map(str::parse::<TaskDispatchState>)
            .transpose()?;
        Ok(TaskFilter {
            state,
            dispatch_state,
            stage: self.stage.map(StageKey::new),
            role: self.role.map(RoleKey::new),
            active_actor: self.active_actor,
            parent_id: self.parent_id,
            workflow: None,
            text: self.text,
            limit: self.limit,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

impl PageQuery {
    pub fn page(&self, default: i64) -> (i64, i64) {
        (
            self.limit.unwrap_or(default).clamp(1, 200),
            self.offset.unwrap_or(0).max(0),
        )
    }
}

#[derive(Debug, Deserialize)]
pub struct TaskOperationRequest {
    pub operation: String,
    pub idempotency_key: String,
}

#[derive(Debug, Deserialize)]
pub struct TaskCommentRequest {
    pub body: String,
}

// ---------------------------------------------------------------------------
// Workflows
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateWorkflowRequest {
    pub title: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub copy_from: Option<WorkflowVersionRef>,
}

impl CreateWorkflowRequest {
    pub fn into_command(self) -> CreateWorkflow {
        CreateWorkflow {
            title: self.title,
            scope: parse_workflow_scope(self.scope.as_deref()),
            copy_from: self.copy_from,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RenameWorkflowRequest {
    pub title: String,
}

impl RenameWorkflowRequest {
    pub fn into_command(self, id: WorkflowId) -> RenameWorkflow {
        RenameWorkflow {
            id,
            title: self.title,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SaveDraftRequest {
    pub body: WorkflowBody,
    pub client_save_id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
pub struct ValidateWorkflowRequest {
    pub body: WorkflowBody,
}

/// HTML form for creating an account workflow, optionally copied from a
/// platform version selected as `workflow_id@version`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct NewWorkflowForm {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub copy_from: String,
}

impl NewWorkflowForm {
    pub fn into_command(self) -> CreateWorkflow {
        CreateWorkflow {
            title: self.title.trim().to_string(),
            scope: parse_workflow_scope(optional_text(&self.scope).as_deref()),
            copy_from: parse_version_ref(&self.copy_from),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RenameWorkflowForm {
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PublishWorkflowForm {
    #[serde(default)]
    pub revision: String,
}

pub fn parse_workflow_scope(value: Option<&str>) -> WorkflowScope {
    match value {
        Some("platform") => WorkflowScope::Platform,
        _ => WorkflowScope::Account,
    }
}

/// Parses the console's `workflow_id@version` copy source select value.
pub fn parse_version_ref(value: &str) -> Option<WorkflowVersionRef> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let (workflow_id, version) = value.rsplit_once('@')?;
    Some(WorkflowVersionRef {
        workflow_id: WorkflowId::new(workflow_id),
        version: version.parse().ok()?,
    })
}

impl SaveDraftRequest {
    pub fn into_command(self, id: WorkflowId, expected_revision: u64) -> SaveWorkflowDraft {
        SaveWorkflowDraft {
            id,
            body: self.body,
            expected_revision,
            client_save_id: self.client_save_id,
        }
    }
}

// ---------------------------------------------------------------------------
// Agent dispatch
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateAgentFromTemplateRequest {
    pub task_id: uuid::Uuid,
    pub role: String,
    pub template_id: String,
}

impl CreateAgentFromTemplateRequest {
    pub fn into_command(self) -> foundry_domain::CreateAgentFromTemplate {
        foundry_domain::CreateAgentFromTemplate {
            task_id: self.task_id,
            role: self.role,
            template_id: self.template_id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AssignAgentRequest {
    pub task_id: uuid::Uuid,
    pub role: String,
    pub agent_definition_id: uuid::Uuid,
}

impl AssignAgentRequest {
    pub fn into_command(self) -> foundry_domain::AssignAgentToTask {
        foundry_domain::AssignAgentToTask {
            task_id: self.task_id,
            role: self.role,
            agent_definition_id: self.agent_definition_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AgentListQuery {
    pub project_id: Option<uuid::Uuid>,
}

#[derive(Debug, Default, Deserialize)]
pub struct AgentTemplateQuery {
    #[serde(default)]
    pub role: Option<String>,
}

// ---------------------------------------------------------------------------
// Arche merge requests
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateMergeRequestRequest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

impl CreateMergeRequestRequest {
    pub fn into_command(self) -> foundry_app::CreateArcheMergeRequest {
        foundry_app::CreateArcheMergeRequest {
            title: self.title,
            description: self.description,
            source_branch: self.source_branch,
            target_branch: self.target_branch,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateMergeRequestForm {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

impl CreateMergeRequestForm {
    pub fn into_command(self) -> foundry_app::CreateArcheMergeRequest {
        foundry_app::CreateArcheMergeRequest {
            title: self.title,
            description: self.description,
            source_branch: self.source_branch,
            target_branch: self.target_branch,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct MergeRequestOperationForm {
    pub operation: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TaskOperationForm {
    pub operation: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MergeRequestCommentForm {
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct BindTaskActorRequest {
    pub role: String,
    pub account_id: uuid::Uuid,
}

// ---------------------------------------------------------------------------
// Task children
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct SpawnChildTaskRequest {
    pub workflow: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub input: serde_json::Value,
    /// Indices of earlier tasks in this batch that must complete first.
    #[serde(default)]
    pub depends_on: Vec<usize>,
}

#[derive(Debug, Deserialize, Default)]
pub struct SpawnChildTasksRequest {
    #[serde(default)]
    pub tasks: Vec<SpawnChildTaskRequest>,
    #[serde(default)]
    pub sequential: bool,
}

#[derive(Debug, Deserialize)]
pub struct DeleteArcheBranchRequest {
    pub branch: String,
}

#[derive(Debug, Deserialize)]
pub struct FollowUpTaskRequest {
    pub issue_id: uuid::Uuid,
    pub workflow: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub input: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Task links
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct AddTaskLinkRequest {
    pub kind: String,
    #[serde(default)]
    pub target_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub url: Option<String>,
    pub title: String,
    pub relation: String,
    /// Make this Issue link the current handling task.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub metadata: serde_json::Value,
}
