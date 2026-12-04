//! In-memory adapters for local development, tests and demos.
//!
//! These are deliberately simple. They implement the same optimistic
//! concurrency contract as the Postgres adapter so the same tests can run
//! against both.
//!
//! One project setting is not implemented here: `skip_human_review` ("跳过所有
//! 人工审批"). The Postgres dispatcher auto-approves a task that lands in
//! `human_review` (`try_auto_approve_human_review`); the in-memory dispatcher
//! leaves the task there, so a test that needs that behaviour has to use
//! Postgres. See the `TaskDispatcher` contract in `foundry-app`.

use foundry_app::{
    AccountFilter, AccountRepository, AgentAdminUseCases, EventError, EventSink, IssueFilter,
    IssueRepository, ProjectFilter, ProjectRepository, QualityRepository, RepoError, ServiceError,
    SessionRepository,
};
use foundry_domain::{
    Account, Actor, AgentDefinition, AgentOverview, AgentTemplateView, AssignAgentToTask,
    CreateAgentFromTemplate, DomainEvent, Issue, IssueKind, IssuePool, IssueSource,
    IssueSourceKind, IssueStatus, MAX_STORED_LEVEL, Project, ProjectQuality, ProjectQualityHistory,
    QualityStage, ReadyTaskView, Session, TaskDAO, TaskIssueCreate, TaskLink, TaskLinkKind,
    TaskLinkRelation, TransitionEvidence,
};
use std::collections::HashMap;
use std::sync::{RwLock, Weak};
use time::OffsetDateTime;
use uuid::Uuid;

mod git_merge_request;
mod merge_request;
mod task;
mod task_link;
mod trigger;
mod workflow;

pub use task::*;
use task_link::MemoryTaskLinks;
use workflow::MemoryWorkflows;

#[derive(Default)]
pub struct InMemoryStore {
    issues: RwLock<HashMap<Uuid, Issue>>,
    accounts: RwLock<HashMap<Uuid, Account>>,
    projects: RwLock<HashMap<Uuid, Project>>,
    sessions: RwLock<HashMap<Uuid, Session>>,
    /// `token_hash -> session id`, the index the Postgres schema maintains
    /// (`sessions_live_idx on sessions (token_hash, expires_at)`).
    ///
    /// `get_by_token_hash` runs on every authenticated request; without the index it scanned
    /// every session this process had ever inserted, so the cost of authenticating one request
    /// grew with the process's whole login history. The index also gives memory the uniqueness
    /// the Postgres column has (`token_hash text not null unique`), which the map keyed by
    /// session id could not: two sessions could share a token hash and the scan returned
    /// whichever came first in hash order.
    session_tokens: RwLock<HashMap<String, Uuid>>,
    pub(crate) tasks: RwLock<MemoryTasks>,
    pub(crate) workflows: RwLock<MemoryWorkflows>,
    pub(crate) task_links: RwLock<MemoryTaskLinks>,
    pub(crate) merge_requests: RwLock<HashMap<Uuid, foundry_domain::ArcheMergeRequestDAO>>,
    pub(crate) git_merge_requests: RwLock<HashMap<Uuid, foundry_domain::GitMergeRequestDAO>>,
    pub(crate) git_review_threads: RwLock<HashMap<Uuid, foundry_domain::GitReviewThreadDAO>>,
    pub(crate) git_review_comments: RwLock<HashMap<Uuid, foundry_domain::GitReviewCommentDAO>>,
    pub(crate) git_merge_request_checks:
        RwLock<HashMap<Uuid, foundry_domain::GitMergeRequestCheckDAO>>,
    pub(crate) git_merge_request_diffs:
        RwLock<HashMap<Uuid, foundry_domain::GitMergeRequestDiffDAO>>,
    pub(crate) triggers: RwLock<Vec<foundry_domain::Trigger>>,
    pub(crate) trigger_runs: RwLock<Vec<foundry_domain::TriggerRun>>,
    quality: RwLock<HashMap<Uuid, ProjectQuality>>,
    quality_history: RwLock<Vec<ProjectQualityHistory>>,
    /// One lock per task, taken for the whole "read the aggregate, apply the events, write
    /// the results back" of `process_partition`.
    ///
    /// The Postgres adapter serializes the partitions of one task by locking its cursor row
    /// (`lock_cursor`), so two consumers - the dispatcher's `process` and the background
    /// `process_pending` - never apply the same pending event twice. Here the aggregate is
    /// cloned out of the store instead, which let both read the same cursor and apply the
    /// same events: the child tasks of one event were created twice, the events appended
    /// twice, and the cursor moved backwards.
    ///
    /// Entries are held weakly so they can be dropped once no caller holds the lock: the map
    /// is keyed by task id and task ids are never reused (`Uuid::now_v7`), so a map that only
    /// ever grew would keep one `Arc<Mutex<()>>` per task this process ever dispatched, long
    /// after `delete_project` removed the task from the store.
    pub(crate) partition_locks: std::sync::Mutex<HashMap<Uuid, Weak<tokio::sync::Mutex<()>>>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue_count(&self) -> usize {
        self.issues.read().expect("lock poisoned").len()
    }

    pub fn account_count(&self) -> usize {
        self.accounts.read().expect("lock poisoned").len()
    }

    pub fn project_count(&self) -> usize {
        self.projects.read().expect("lock poisoned").len()
    }

    /// Build the issues and links a task event asks for **without writing them**.
    ///
    /// The caller stores them once the whole partition has been applied. Writing them from
    /// inside the event loop left issues and `TaskLink` rows behind whenever a later event in
    /// the same batch was rejected: the task's state, events and cursor were discarded, but the
    /// issue and its link stayed, pointing at a task that never advanced - and a retry created
    /// another copy, because the new rows carry new ids so `insert_link`'s duplicate check
    /// never matched.
    ///
    /// `reference` is `<workflow>:<task id>` of the task that ran the mutation, the same value
    /// `persist_created_issues` writes in the Postgres adapter (`crates/adapters/postgres/src/
    /// task.rs`). It used to be the link's task id, which is a different task whenever the
    /// issue comes from a host workflow: `WorkflowContext::create_issue` creates a child task
    /// and sets `link_task_id` to that child, so the two adapters stored different data for the
    /// same domain event - `IssueSource.reference` is the only pointer from an issue back to
    /// the run that produced it, and a test asserting the Postgres value failed here.
    pub(crate) fn build_task_issues(
        task: &TaskDAO,
        issues: &[TaskIssueCreate],
    ) -> Result<Vec<(Issue, TaskLink)>, RepoError> {
        let mut built = Vec::with_capacity(issues.len());
        for spec in issues {
            let kind = IssueKind::parse(&spec.kind)
                .ok_or_else(|| RepoError::Invalid(format!("unknown issue kind {:?}", spec.kind)))?;
            let relation = TaskLinkRelation::parse(&spec.relation).ok_or_else(|| {
                RepoError::Invalid(format!("unknown link relation {:?}", spec.relation))
            })?;
            // The link points at the task the issue was asked for; the source reference always
            // names the task whose mutation asked for it.
            let link_task_id = spec.link_task_id.unwrap_or(task.id);
            let mut issue = Issue::new(
                task.project_id,
                spec.title.clone(),
                spec.description.clone(),
                kind,
                IssueSource {
                    kind: IssueSourceKind::Internal,
                    reference: Some(format!("{}:{}", task.workflow.as_str(), task.id)),
                },
                Actor::System,
            )
            .map_err(|error| RepoError::Invalid(error.to_string()))?;
            if let Some(pool) = &spec.pool {
                let pool = IssuePool::parse(pool)
                    .ok_or_else(|| RepoError::Invalid(format!("unknown issue pool {pool:?}")))?;
                issue
                    .transition_to(
                        IssueStatus::Pooled,
                        &Actor::System,
                        TransitionEvidence {
                            resolution: None,
                            duplicate_of: None,
                            pool: Some(pool),
                        },
                    )
                    .map_err(|error| RepoError::Invalid(error.to_string()))?;
            }
            let link = TaskLink {
                id: Uuid::now_v7(),
                task_id: link_task_id,
                kind: TaskLinkKind::Issue,
                target_id: Some(issue.id),
                url: None,
                title: issue.title.clone(),
                relation,
                active: true,
                created_by: Actor::System,
                created_at: OffsetDateTime::now_utc(),
                metadata: serde_json::json!({}),
            };
            built.push((issue, link));
        }
        Ok(built)
    }
}

/// The in-memory adapter keeps no managed-agent state. Tests use this no-op;
/// the real management plane is Postgres + the control-plane supervisor.
#[derive(Default)]
pub struct MemoryAgentAdmin;

#[async_trait::async_trait]
impl AgentAdminUseCases for MemoryAgentAdmin {
    async fn overview(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<AgentOverview, ServiceError> {
        Ok(AgentOverview::default())
    }

    async fn agents(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<Vec<AgentDefinition>, ServiceError> {
        Ok(Vec::new())
    }

    async fn ready_tasks(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<Vec<ReadyTaskView>, ServiceError> {
        Ok(Vec::new())
    }

    async fn ensure_project_dispatcher(&self, _project_id: Uuid) {}

    async fn templates(
        &self,
        _actor: Actor,
        _role: Option<String>,
    ) -> Result<Vec<AgentTemplateView>, ServiceError> {
        Ok(Vec::new())
    }

    async fn create_from_template(
        &self,
        _actor: Actor,
        _command: CreateAgentFromTemplate,
    ) -> Result<AgentDefinition, ServiceError> {
        Err(ServiceError::Forbidden(
            "agent dispatch is not available in the memory adapter".to_string(),
        ))
    }

    async fn assign_task(
        &self,
        _actor: Actor,
        _command: AssignAgentToTask,
    ) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn start(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn stop(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn restart(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl IssueRepository for InMemoryStore {
    async fn insert(&self, issue: &Issue) -> Result<(), RepoError> {
        // An issue points at its project - `issues.project_id references projects (id)` in
        // `migrations/0002_issues.sql` - so the project row is re-checked under the write that
        // stores the issue, in the `projects` -> `issues` order `ProjectRepository::delete`
        // takes the same two locks in. Without it, `IssueService::create` (which checks the
        // project and the member role and then writes) let a `DELETE /projects/{id}` land in
        // between: the issue was stored after `delete` had already run its `issues.retain`, so
        // the row pointed at a project that no longer existed. `list` needs a live project id
        // to reach it and `delete` does not run twice, so no entry point could read or clean it
        // again, while `save`/`transition` kept writing to the orphan they can still find by
        // id. Postgres answers the same request with a foreign-key error and stores nothing.
        let projects = self.projects.read().expect("lock poisoned");
        let mut issues = self.issues.write().expect("lock poisoned");
        if !projects.contains_key(&issue.project_id) {
            return Err(RepoError::NotFound);
        }
        if issues.contains_key(&issue.id) {
            return Err(RepoError::Backend(format!(
                "issue {} already exists",
                issue.id
            )));
        }
        issues.insert(issue.id, issue.clone());
        Ok(())
    }

    async fn save(&self, issue: &Issue, expected_version: u32) -> Result<(), RepoError> {
        // The same re-check as `insert`, under the same locks and in the same order: an update
        // of an issue whose project row is gone is an update of a row the project delete should
        // have taken with it (both adapters delete a project's issues), so the issue is
        // `NotFound` here instead of being written back as an orphan.
        let projects = self.projects.read().expect("lock poisoned");
        let mut issues = self.issues.write().expect("lock poisoned");
        if !projects.contains_key(&issue.project_id) {
            return Err(RepoError::NotFound);
        }
        let stored = issues.get(&issue.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        issues.insert(issue.id, issue.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Issue>, RepoError> {
        Ok(self.issues.read().expect("lock poisoned").get(&id).cloned())
    }

    async fn list(&self, project_id: Uuid, filter: IssueFilter) -> Result<Vec<Issue>, RepoError> {
        let issues = self.issues.read().expect("lock poisoned");
        let mut result: Vec<Issue> = issues
            .values()
            .filter(|issue| issue.project_id == project_id)
            .filter(|issue| {
                filter.status.is_none_or(|status| issue.status == status)
                    && filter.kind.is_none_or(|kind| issue.kind == kind)
                    && filter
                        .source
                        .is_none_or(|source| issue.source.kind == source)
                    && filter.assignee.as_ref().is_none_or(|assignee| {
                        issue.assignee.as_ref().is_some_and(|a| a.id() == assignee)
                    })
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        issue.title.to_lowercase().contains(&needle)
                            || issue.description.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        // Newest first: the issue inbox is a queue, not an archive.
        result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(result)
    }
}

#[async_trait::async_trait]
impl AccountRepository for InMemoryStore {
    async fn insert(&self, account: &Account) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        if accounts.contains_key(&account.id) {
            return Err(RepoError::Duplicate(format!("account id {}", account.id)));
        }
        if accounts
            .values()
            .any(|stored| stored.handle.eq_ignore_ascii_case(&account.handle))
        {
            return Err(RepoError::Duplicate(format!(
                "account handle {}",
                account.handle
            )));
        }
        accounts.insert(account.id, account.clone());
        Ok(())
    }

    async fn save(&self, account: &Account, expected_version: u32) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        if accounts
            .values()
            .any(|stored| stored.id != account.id && stored.handle == account.handle)
        {
            return Err(RepoError::Duplicate(format!(
                "account handle {}",
                account.handle
            )));
        }
        let stored = accounts.get(&account.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        accounts.insert(account.id, account.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Account>, RepoError> {
        Ok(self
            .accounts
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    async fn get_by_handle(&self, handle: &str) -> Result<Option<Account>, RepoError> {
        let handle = handle.trim().to_lowercase();
        Ok(self
            .accounts
            .read()
            .expect("lock poisoned")
            .values()
            .find(|account| account.handle == handle)
            .cloned())
    }

    async fn list(&self, filter: AccountFilter) -> Result<Vec<Account>, RepoError> {
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut result: Vec<Account> = accounts
            .values()
            .filter(|account| {
                filter.kind.is_none_or(|kind| account.kind == kind)
                    && filter.status.is_none_or(|status| account.status == status)
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        account.handle.contains(&needle)
                            || account.display_name.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        result.sort_by(|a, b| a.handle.cmp(&b.handle));
        Ok(result)
    }
}

#[async_trait::async_trait]
impl ProjectRepository for InMemoryStore {
    async fn insert(&self, project: &Project) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        if projects.contains_key(&project.id) {
            return Err(RepoError::Duplicate(format!("project id {}", project.id)));
        }
        projects.insert(project.id, project.clone());
        Ok(())
    }

    async fn insert_with_root(
        &self,
        project: &Project,
        root: &TaskDAO,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        // The `projects` -> `tasks` lock pair of `task::write`, taken for writing because this
        // call stores the project row itself.
        let (mut projects, mut tasks) = self.lock_project_write_tasks();
        if projects.contains_key(&project.id) {
            return Err(RepoError::Duplicate(format!("project id {}", project.id)));
        }
        // The project row and its root task are stored together, as the Postgres adapter does
        // in one transaction (`insert_with_root`). The project is the one row the root task
        // points at that is not in `projects` yet - this call is what stores it - so it goes in
        // first, under the same `projects` write lock, and comes back out when the task is
        // refused: no reader can see either half on its own, and a refused call leaves the
        // store as it found it.
        projects.insert(project.id, project.clone());
        if let Err(error) = Self::write_task(&projects, &mut tasks, root, &[], events) {
            projects.remove(&project.id);
            return Err(error);
        }
        Ok(())
    }

    async fn save(&self, project: &Project, expected_version: u32) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        let stored = projects.get(&project.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        projects.insert(project.id, project.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Project>, RepoError> {
        Ok(self
            .projects
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    async fn delete(&self, id: Uuid, expected_version: u32) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        let stored = projects.get(&id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }

        let task_ids = self
            .tasks
            .write()
            .expect("lock poisoned")
            .delete_project(id);
        self.task_links
            .write()
            .expect("lock poisoned")
            .delete_tasks(&task_ids);
        self.issues
            .write()
            .expect("lock poisoned")
            .retain(|_, issue| issue.project_id != id);
        self.merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id);
        self.git_merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id);
        self.git_review_threads
            .write()
            .expect("lock poisoned")
            .retain(|_, thread| thread.project_id != id);
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .retain(|_, comment| comment.project_id != id);
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .retain(|_, check| check.project_id != id);
        self.git_merge_request_diffs
            .write()
            .expect("lock poisoned")
            .retain(|_, diff| diff.project_id != id);
        self.quality.write().expect("lock poisoned").remove(&id);
        self.quality_history
            .write()
            .expect("lock poisoned")
            .retain(|entry| entry.project_id != id);
        // Triggers and their runs belong to the project as well - Postgres gets this from
        // `on delete cascade`. A left-behind trigger stays due forever: `list_due` keeps
        // selecting it, `run_trigger` fails on the missing project, and `next_run_at` is
        // only advanced on success, so every scheduler tick retried it without a trace.
        let removed_triggers: Vec<Uuid> = {
            let mut triggers = self.triggers.write().expect("lock poisoned");
            let removed = triggers
                .iter()
                .filter(|trigger| trigger.project_id == id)
                .map(|trigger| trigger.id)
                .collect::<Vec<_>>();
            triggers.retain(|trigger| trigger.project_id != id);
            removed
        };
        self.trigger_runs
            .write()
            .expect("lock poisoned")
            .retain(|run| !removed_triggers.contains(&run.trigger_id));
        projects.remove(&id);
        Ok(())
    }

    async fn list(&self, filter: ProjectFilter) -> Result<Vec<Project>, RepoError> {
        let projects = self.projects.read().expect("lock poisoned");
        let mut result: Vec<Project> = projects
            .values()
            .filter(|project| {
                filter.status.is_none_or(|status| project.status == status)
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        project.name.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        result.sort_by_key(|project| project.created_at);
        Ok(result)
    }
}

#[async_trait::async_trait]
impl QualityRepository for InMemoryStore {
    async fn project_quality(&self, project_id: Uuid) -> Result<ProjectQuality, RepoError> {
        // The same answer the Postgres adapter gives: a project that is not there is
        // `NotFound` (404), not a default grade that pretends the project has one, and a
        // read does not create the row it reads. The project guard is bound to a local so it
        // covers the grade read too: as a temporary in the `if` it was dropped before the
        // `quality` read, and a `ProjectRepository::delete` landing in between answered a
        // deleted project with a grade of all zeroes. This is the same guard-then-read the
        // write path (`apply_quality`) already takes, in the same `projects` -> `quality`
        // order as `delete`.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
        }
        let quality = self.quality.read().expect("lock poisoned");
        Ok(quality.get(&project_id).copied().unwrap_or_default())
    }

    async fn project_quality_history(
        &self,
        project_id: Uuid,
    ) -> Result<Vec<ProjectQualityHistory>, RepoError> {
        let mut result = self
            .quality_history
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|entry| entry.project_id == project_id)
            .cloned()
            .collect::<Vec<_>>();
        result.sort_by_key(|entry| std::cmp::Reverse((entry.created_at, entry.id)));
        Ok(result)
    }

    async fn raise_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        self.apply_quality(project_id, stage, level, source, task_id, evidence, true)
    }

    async fn set_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        self.apply_quality(project_id, stage, level, source, task_id, evidence, false)
    }
}

impl InMemoryStore {
    // The grade, its source and the evidence are one write; the flag says whether a
    // lower grade may replace a higher one, as in the Postgres adapter.
    #[allow(clippy::too_many_arguments)]
    fn apply_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
        only_raise: bool,
    ) -> Result<ProjectQuality, RepoError> {
        if level > MAX_STORED_LEVEL {
            return Err(RepoError::Invalid(format!(
                "quality level {level} is outside 0..=4"
            )));
        }
        // The project row, the grade and the history entry are one write: the check used to be
        // a temporary read guard that was dropped at the end of the `if`, and `quality` was
        // taken after it, so a `ProjectRepository::delete` landing in between left a grade and
        // a `ProjectQualityHistory` entry behind for a project that no longer existed -
        // Postgres drops both with the project (`project_id ... on delete cascade`,
        // `migrations/0070_project_quality.sql`). The history read does not check the project,
        // so the leftover entry was still returned for the deleted id. The guard is kept for the
        // whole check-and-write now, in the `projects` -> `quality` -> `quality_history` order
        // `delete` takes the same locks in.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
        }
        let mut quality = self.quality.write().expect("lock poisoned");
        let value = quality.entry(project_id).or_default();
        let old = value.level(stage);
        let new = if only_raise { old.max(level) } else { level };
        if new != old {
            value.set_level(stage, new).map_err(RepoError::Invalid)?;
            self.quality_history
                .write()
                .expect("lock poisoned")
                .push(ProjectQualityHistory {
                    id: Uuid::now_v7(),
                    project_id,
                    stage,
                    old_level: old,
                    new_level: new,
                    source: source.to_owned(),
                    task_id,
                    evidence: evidence.to_owned(),
                    created_at: OffsetDateTime::now_utc(),
                });
        }
        Ok(*value)
    }
}

#[async_trait::async_trait]
impl SessionRepository for InMemoryStore {
    async fn insert(&self, session: &Session) -> Result<(), RepoError> {
        // `sessions` -> `session_tokens` is the order every path here takes them in.
        let mut sessions = self.sessions.write().expect("lock poisoned");
        if sessions.contains_key(&session.id) {
            return Err(RepoError::Duplicate(format!("session id {}", session.id)));
        }
        let mut tokens = self.session_tokens.write().expect("lock poisoned");
        if tokens.contains_key(&session.token_hash) {
            return Err(RepoError::Duplicate(format!(
                "session token {}",
                session.token_hash
            )));
        }
        tokens.insert(session.token_hash.clone(), session.id);
        sessions.insert(session.id, session.clone());
        Ok(())
    }

    async fn get_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, RepoError> {
        let sessions = self.sessions.read().expect("lock poisoned");
        let tokens = self.session_tokens.read().expect("lock poisoned");
        let Some(id) = tokens.get(token_hash) else {
            return Ok(None);
        };
        Ok(sessions.get(id).cloned())
    }

    async fn save(&self, session: &Session) -> Result<(), RepoError> {
        let mut sessions = self.sessions.write().expect("lock poisoned");
        let Some(stored) = sessions.get(&session.id) else {
            return Err(RepoError::NotFound);
        };
        let previous_token = stored.token_hash.clone();
        if previous_token != session.token_hash {
            let mut tokens = self.session_tokens.write().expect("lock poisoned");
            if tokens
                .get(&session.token_hash)
                .is_some_and(|id| *id != session.id)
            {
                return Err(RepoError::Duplicate(format!(
                    "session token {}",
                    session.token_hash
                )));
            }
            if tokens.get(&previous_token) == Some(&session.id) {
                tokens.remove(&previous_token);
            }
            tokens.insert(session.token_hash.clone(), session.id);
        }
        sessions.insert(session.id, session.clone());
        Ok(())
    }
}

#[derive(Default)]
pub struct InMemoryEventSink {
    events: RwLock<Vec<DomainEvent>>,
}

impl InMemoryEventSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<DomainEvent> {
        self.events.read().expect("lock poisoned").clone()
    }
}

#[async_trait::async_trait]
impl EventSink for InMemoryEventSink {
    async fn publish(&self, events: &[DomainEvent]) -> Result<(), EventError> {
        self.events
            .write()
            .expect("lock poisoned")
            .extend_from_slice(events);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_app::{IssueRepository, ProjectRepository, QualityRepository};
    use foundry_domain::{
        AccountKind, AccountRole, Actor, IssueKind, IssueSource, IssueSourceKind, Project,
        ProjectRole,
    };

    fn project() -> Project {
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Admin,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        Project::new("Foundry", None, "git@example.com:test/repo.git", owner.id).unwrap()
    }

    fn issue(project_id: Uuid, title: &str) -> Issue {
        Issue::new(
            project_id,
            title,
            "描述",
            IssueKind::Feedback,
            IssueSource {
                kind: IssueSourceKind::Customer,
                reference: None,
            },
            Actor::human("reporter"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn issue_save_rejects_stale_version() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let original = issue(project.id, "退款太慢");
        IssueRepository::insert(&store, &original).await.unwrap();

        let mut updated = original.clone();
        updated.title = "退款很慢".to_string();
        updated.version = 2;
        IssueRepository::save(&store, &updated, 1).await.unwrap();

        let stale = IssueRepository::save(&store, &updated, 1).await;
        assert!(matches!(
            stale,
            Err(RepoError::Conflict {
                expected: 1,
                actual: 2
            })
        ));
    }

    #[tokio::test]
    async fn issue_list_filters_and_sorts_newest_first() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let first = issue(project.id, "第一条");
        let mut second = issue(project.id, "第二条");
        second.kind = IssueKind::Bug;
        IssueRepository::insert(&store, &first).await.unwrap();
        IssueRepository::insert(&store, &second).await.unwrap();

        let bugs = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                kind: Some(IssueKind::Bug),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(bugs.len(), 1);
        assert_eq!(bugs[0].title, "第二条");
    }

    /// An issue is not written into a project that is no longer there, and neither is an
    /// update of an issue the project delete took with it.
    ///
    /// `IssueService::create` checks the project and the member role and *then* writes, so a
    /// `DELETE /projects/{id}` landing in between used to store the issue after
    /// `ProjectRepository::delete` had already run its `issues.retain`: the row pointed at a
    /// project that no longer existed, `list` needs a live project id to reach it, `delete`
    /// does not run twice, and `save`/`transition` kept writing to the orphan they can still
    /// find by id. Postgres refuses the same insert on `issues.project_id references projects
    /// (id)` (`migrations/0002_issues.sql`) and deletes the issue together with its project.
    #[tokio::test]
    async fn an_issue_is_not_written_into_a_project_that_is_gone() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let existing = issue(project.id, "退款太慢");
        IssueRepository::insert(&store, &existing).await.unwrap();

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        let late = issue(project.id, "退款太慢");
        assert!(matches!(
            IssueRepository::insert(&store, &late).await,
            Err(RepoError::NotFound)
        ));
        let mut updated = existing.clone();
        updated.title = "退款很慢".to_string();
        updated.version = 2;
        assert!(matches!(
            IssueRepository::save(&store, &updated, 1).await,
            Err(RepoError::NotFound)
        ));
        assert_eq!(
            store.issue_count(),
            0,
            "an issue of a deleted project was stored"
        );
    }

    /// A grade is not written for a project that is no longer there.
    ///
    /// `POST /projects/{id}/quality` checks the project and the member role and then writes the
    /// grade and its history entry, so a `DELETE /projects/{id}` landing in between left a
    /// `ProjectQualityHistory` row behind for a project that was gone: `project_quality`
    /// re-checks the project, but `project_quality_history` does not, so the entry was still
    /// returned for the deleted id. Postgres drops both rows with the project (`project_id ...
    /// on delete cascade`, `migrations/0070_project_quality.sql`).
    #[tokio::test]
    async fn a_quality_level_is_not_written_for_a_project_that_is_gone() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        QualityRepository::set_project_quality(
            &store,
            project.id,
            QualityStage::Code,
            2,
            "test",
            None,
            "first",
        )
        .await
        .unwrap();

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        for written in [
            QualityRepository::raise_project_quality(
                &store,
                project.id,
                QualityStage::Code,
                4,
                "test",
                None,
                "late",
            )
            .await,
            QualityRepository::set_project_quality(
                &store,
                project.id,
                QualityStage::Product,
                3,
                "test",
                None,
                "late",
            )
            .await,
        ] {
            assert!(matches!(written, Err(RepoError::NotFound)));
        }
        assert!(
            QualityRepository::project_quality_history(&store, project.id)
                .await
                .unwrap()
                .is_empty(),
            "the grade of a deleted project was stored"
        );
    }

    #[tokio::test]
    async fn duplicate_handles_and_project_ids_are_rejected() {
        let store = InMemoryStore::new();
        let first = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        AccountRepository::insert(&store, &first).await.unwrap();

        let duplicate = Account::new(
            "Alice",
            "Another Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        assert!(matches!(
            AccountRepository::insert(&store, &duplicate).await,
            Err(RepoError::Duplicate(_))
        ));

        let project =
            Project::new("Foundry", None, "git@example.com:test/repo.git", first.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let duplicate_project = project.clone();
        assert!(matches!(
            ProjectRepository::insert(&store, &duplicate_project).await,
            Err(RepoError::Duplicate(_))
        ));
    }

    #[tokio::test]
    async fn project_membership_is_persisted() {
        let store = InMemoryStore::new();
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let project =
            Project::new("Foundry", None, "git@example.com:test/repo.git", owner.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let loaded = ProjectRepository::get(&store, project.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.role_of(owner.id), Some(ProjectRole::Owner));
    }
}
