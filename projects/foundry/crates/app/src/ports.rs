use crate::error::{EventError, RepoError, ServiceError};
use foundry_domain::{
    Account, AccountKind, AccountStatus, Actor, DomainEvent, Issue, IssueComment, IssueKind,
    IssuePool, IssueSourceKind, IssueStatus, Project, ProjectQuality, ProjectQualityHistory,
    ProjectStatus, QualityStage, Session,
};
use uuid::Uuid;

/// Allocates a server-side Arche repository for a new project.
#[async_trait::async_trait]
pub trait ArcheProvisioner: Send + Sync {
    /// Create a repository named `repo` with an initial branch and record the
    /// read-only source Git URL in its repository metadata.
    /// Returns the concrete remote URL (for local servers usually HTTP).
    async fn create_arche(
        &self,
        repo: &str,
        branch: &str,
        source_url: &str,
    ) -> Result<String, String>;

    /// Undo `create_arche` for a project that was never persisted.
    ///
    /// `ProjectService::create` provisions the repository before the project row
    /// exists; if the row cannot be written the repository has no owner and no
    /// later cleanup can find it (the name is a fresh project id).
    async fn delete_arche(&self, repo: &str) -> Result<(), String>;
}

/// Creates the Fornax-hosted Git repository for a new project.
#[async_trait::async_trait]
pub trait GitProvisioner: Send + Sync {
    /// Create the hosted repository, point its `origin` at `upstream` when
    /// non-empty, and start importing `branch`. Returns the URL agents use.
    async fn create_repository(
        &self,
        project_id: Uuid,
        upstream: &str,
        branch: &str,
    ) -> Result<String, String>;

    /// Remove the hosted repository and any import state for a project.
    async fn remove_repository(&self, project_id: Uuid) -> Result<(), String>;
}

/// Storage for issues. Same optimistic concurrency contract as requirements.
#[async_trait::async_trait]
pub trait IssueRepository: Send + Sync {
    async fn insert(&self, issue: &Issue) -> Result<(), RepoError>;

    async fn save(&self, issue: &Issue, expected_version: u32) -> Result<(), RepoError>;

    async fn get(&self, id: Uuid) -> Result<Option<Issue>, RepoError>;

    /// Listing always requires a project. There is no cross-project query path.
    async fn list(&self, project_id: Uuid, filter: IssueFilter) -> Result<Vec<Issue>, RepoError>;

    /// Append one comment to an issue.
    ///
    /// A discussion row is append-only, so adding one must not rewrite the aggregate: `save`
    /// stores the whole snapshot - including every earlier comment and its `issue_comments`
    /// rows, which the Postgres adapter deletes and re-inserts one by one - so the cost of the
    /// N-th comment grew with N, and two people commenting at the same time collided on the
    /// issue's `version` even though their rows do not conflict. This write checks
    /// `expected_version` for the commenter who asked, appends the row and bumps the version,
    /// and leaves the other comments alone.
    ///
    /// `events` are the events of this one append (a single `IssueCommented` carrying the new
    /// comment): the row and its event are one write, so a caller that sees success also knows
    /// the event was recorded.
    async fn add_comment(
        &self,
        issue_id: Uuid,
        comment: &IssueComment,
        expected_version: u32,
        events: &[DomainEvent],
    ) -> Result<(), RepoError>;
}

#[derive(Debug, Clone, Default)]
pub struct IssueFilter {
    pub status: Option<IssueStatus>,
    pub kind: Option<IssueKind>,
    pub source: Option<IssueSourceKind>,
    pub assignee: Option<String>,
    /// Pool an issue waits in while it is `Pooled`. Answers the pool tools with one query
    /// instead of filtering the project's whole issue list in the caller.
    pub pool: Option<IssuePool>,
    /// Case-insensitive substring match on title and description.
    pub text: Option<String>,
    /// Most rows this query may answer with; `None` asks for every match.
    ///
    /// The inbox of a long-lived project only grows, and `list` is the read path behind the
    /// issue page, the JSON listing and the pool tools, so a filter without a bound turns
    /// each of those requests into a copy of the project's whole history. Adapters apply
    /// this in the query rather than after reading every row.
    pub limit: Option<usize>,
    /// Rows to skip before the first answer, for the pages after the first.
    pub offset: Option<usize>,
}

#[async_trait::async_trait]
pub trait AccountRepository: Send + Sync {
    /// Insert an account together with the events the write produces.
    ///
    /// The account row and its `AccountCreated` event are one unit of work. Publishing the
    /// event afterwards made the two answers independent: `POST /api/v1/accounts` returned
    /// `500` although the row was already stored (the retry answered "handle already exists"),
    /// and the audit event was missing for good.
    async fn insert(&self, account: &Account, events: &[DomainEvent]) -> Result<(), RepoError>;

    /// Save `account`, refusing a write that would leave the platform without an
    /// active administrator, and append the events of that write.
    ///
    /// Demoting or suspending the last active administrator cannot be undone through the
    /// API (`create`/`update`/`list` all require an administrator whose row is active), so
    /// "another active administrator remains" and the write itself have to be one step.
    /// Read the count and write afterwards, and two administrators demoting each other
    /// each see the other's row and both succeed - a state only a database edit can undo.
    ///
    /// The rule only applies to a demotion or suspension of an active administrator; any
    /// other write is saved even on an installation that already has no active
    /// administrator.
    async fn save_keeping_an_active_admin(
        &self,
        account: &Account,
        expected_version: u32,
        events: &[DomainEvent],
    ) -> Result<(), RepoError>;

    /// Insert the first administrator, but only while the account table is empty.
    ///
    /// This is the only unauthenticated account write in the system. Checking
    /// `setup_required` and inserting afterwards lets two requests that arrive together
    /// both see an empty table and write two administrators, so the emptiness check
    /// belongs inside the same write as the insert.
    async fn insert_first_admin(
        &self,
        account: &Account,
        events: &[DomainEvent],
    ) -> Result<(), RepoError>;

    async fn get(&self, id: Uuid) -> Result<Option<Account>, RepoError>;

    async fn get_by_handle(&self, handle: &str) -> Result<Option<Account>, RepoError>;

    /// Read the accounts behind a set of ids in one query.
    ///
    /// A page that shows a project's members reads one account per member; asking for the
    /// set keeps that page's cost tied to the project rather than to how many members it
    /// happens to have, and keeps the reads out of a loop that also does authorization.
    async fn get_many(&self, ids: &[Uuid]) -> Result<Vec<Account>, RepoError>;

    async fn list(&self, filter: AccountFilter) -> Result<Vec<Account>, RepoError>;
}

#[derive(Debug, Clone, Default)]
pub struct AccountFilter {
    pub kind: Option<AccountKind>,
    pub status: Option<AccountStatus>,
    /// Case-insensitive substring match on handle and display name.
    pub text: Option<String>,
}

#[async_trait::async_trait]
pub trait ProjectRepository: Send + Sync {
    async fn insert(&self, project: &Project) -> Result<(), RepoError>;

    /// Insert a project and its root Task in one transaction, appending the
    /// project and task events atomically.
    async fn insert_with_root(
        &self,
        project: &Project,
        root: &foundry_domain::TaskDAO,
        events: &[DomainEvent],
    ) -> Result<(), RepoError>;

    async fn save(&self, project: &Project, expected_version: u32) -> Result<(), RepoError>;

    /// Permanently delete a project and every row scoped to it.
    async fn delete(&self, id: Uuid, expected_version: u32) -> Result<(), RepoError>;

    async fn get(&self, id: Uuid) -> Result<Option<Project>, RepoError>;

    async fn list(&self, filter: ProjectFilter) -> Result<Vec<Project>, RepoError>;
}

#[async_trait::async_trait]
pub trait QualityRepository: Send + Sync {
    async fn project_quality(&self, project_id: Uuid) -> Result<ProjectQuality, RepoError>;

    /// The newest `limit` entries of the project's grade history.
    ///
    /// Every `raise`/`set` appends a row and nothing removes one, so "the history of this
    /// project" is unbounded while the page that shows it is fixed in size. The bound
    /// belongs to the query (newest first, then `limit`) instead of being applied to a
    /// vector that has already read the whole table.
    async fn project_quality_history(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ProjectQualityHistory>, RepoError>;

    async fn raise_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError>;

    async fn set_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError>;
}

#[derive(Debug, Clone, Default)]
pub struct ProjectFilter {
    pub status: Option<ProjectStatus>,
    /// Case-insensitive substring match on the project name.
    pub text: Option<String>,
    /// Only the projects this account is a member of.
    ///
    /// `ProjectService::list_visible` used to read every project (and every member row) and
    /// then `retain` on membership, so a member's project list cost the whole table. The
    /// condition belongs to the query: the answer is the same, the rows read are not.
    pub member: Option<Uuid>,
    /// Most rows this query may answer with; `None` asks for every match.
    pub limit: Option<usize>,
    /// Rows to skip before the first answer.
    pub offset: Option<usize>,
}

#[async_trait::async_trait]
pub trait SessionRepository: Send + Sync {
    async fn insert(&self, session: &Session) -> Result<(), RepoError>;

    async fn get_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, RepoError>;

    async fn save(&self, session: &Session) -> Result<(), RepoError>;
}

/// Append-only sink for domain events.
#[async_trait::async_trait]
pub trait EventSink: Send + Sync {
    async fn publish(&self, events: &[DomainEvent]) -> Result<(), EventError>;
}

/// What an actor is trying to do. Policies are evaluated against this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    CreateIssue,
    CommentIssue,
    TriageIssue,
    TransitionIssue { from: IssueStatus, to: IssueStatus },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    Issues,
    Issue(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionContext {
    pub actor: Actor,
    pub action: Action,
    pub resource: Resource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDenied {
    pub reason: String,
}

impl PolicyDenied {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl From<PolicyDenied> for ServiceError {
    fn from(denied: PolicyDenied) -> Self {
        ServiceError::Forbidden(denied.reason)
    }
}

/// Decide whether an action is allowed.
///
/// The real implementation is expected to call an external policy engine
/// (OPA, Cedar, ...) with the actor, action and resource. The MVP ships a
/// hard-coded demo policy.
pub trait PolicyEngine: Send + Sync {
    fn check(&self, context: &ActionContext) -> Result<(), PolicyDenied>;
}
