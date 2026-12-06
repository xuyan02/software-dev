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
//! Postgres. See the `TaskDispatcher` contract in `fornax-app`.
//!
//! The store is one type over one struct of rows, and each aggregate's
//! repository is its own module, the way the Postgres adapter's are: `account`,
//! `code_comment`, `file_quality`, `git_merge_request`, `issue`, `merge_request`,
//! `project`, `quality`, `session`, `task`, `task_relation`, `trigger` and
//! `workflow`. `admin` is the managed-agent surface and `events` the event sink -
//! neither holds persisted state - and `page` holds the shared `limit`/`offset`
//! window. A module owns the rules of its aggregate - which rows a write
//! re-checks and in which lock order - so changing one aggregate is not read
//! through the others.
//!
//! The duplicate-key error class is the Postgres adapter's as well: a write that
//! stores an id another row already holds is `RepoError::Duplicate` (Postgres maps SQLSTATE
//! 23505 to it, and the service layer answers 409), never `RepoError::Backend`. The one
//! write that replaces its own row is `git_merge_request::save_diff`: its delete-and-insert
//! accepts a replay of the same id for the same request, like the Postgres adapter's, and
//! answers `Ok(())` for it (see that note). In the
//! write paths that re-check a foreign key (see each module's own note: `issue`,
//! `merge_request`, `git_merge_request::insert`/`insert_thread`/`insert_check`/`save_diff`,
//! `code_comment`, `file_quality`, `task_relation`) a row that is not there is refused the way
//! the foreign key would, as `RepoError::NotFound`. The schema's `check`s are executed on those
//! writes as well, and answer `RepoError::Invalid`: `file_quality_scores.level` outside 1..=4,
//! `code_comments.line` below 1, `author_kind` outside its allowed set on `code_comments`,
//! `code_comment_replies`, `git_review_threads` and `git_review_comments`, and
//! `arche_merge_requests` whose source and target branch are the same - on all three paths that
//! write that pair (`insert`, `insert_with_task`, `update_commits`). `save_state` writes
//! `code_comments.resolved_by`/`closed_by` only for an account that is there (`NotFound`), like
//! the author columns of the rows that point at an account. The writes whose trait answers
//! `bool` keep their own contract instead: `git_merge_request::add_comment` answers
//! `Ok(false)` for a thread that is gone or not open, and `insert_thread` answers
//! `RepoError::Invalid` when the comment and the thread it names disagree, rather than the
//! `NotFound` a foreign key would give. `RepoError::NotFound` and `RepoError::Invalid` are the
//! Postgres adapter's answers too: `map_write_error` maps SQLSTATE 23503 (foreign key) and
//! 23514 (check) to them, so on the write paths listed above the same write reaches the caller
//! as 404/409 on both backends instead of a 500 on one. Two schema rules stay outside that
//! agreement deliberately: `project_members.account_id` is not re-checked, because this store
//! keeps the member and Postgres answers `Backend` on purpose (see its `insert_members` note);
//! and a replayed `(task_id, idempotency_key)` on `task_operations` is `Ok(())` on both
//! adapters rather than `Duplicate`, because the Postgres dispatcher pre-checks the same pair
//! and the unique index is only the concurrent race guard (see `task::partition`).

use fornax_domain::{
    Account, ArcheMergeRequestDAO, CodeCommentDAO, CodeCommentReplyDAO, CodeCommentTaskRelation,
    DomainEvent, GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO,
    GitReviewCommentDAO, GitReviewThreadDAO, Issue, IssueTaskRelation, Project, ProjectQuality,
    ProjectQualityHistory, Session, Trigger, TriggerRun,
};
use std::collections::HashMap;
use std::sync::{RwLock, Weak};
use uuid::Uuid;

mod account;
mod admin;
mod code_comment;
mod events;
mod file_quality;
mod git_merge_request;
mod issue;
mod merge_request;
mod page;
mod project;
mod quality;
mod session;
mod task;
mod task_relation;
mod trigger;
mod workflow;

pub use admin::MemoryAgentAdmin;
pub use events::InMemoryEventSink;
pub use task::InMemoryTaskDispatcher;
pub(crate) use task::MemoryTasks;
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
    pub(crate) issue_task_relations: RwLock<Vec<IssueTaskRelation>>,
    pub(crate) code_comment_task_relations: RwLock<Vec<CodeCommentTaskRelation>>,
    pub(crate) merge_requests: RwLock<HashMap<Uuid, ArcheMergeRequestDAO>>,
    pub(crate) git_merge_requests: RwLock<HashMap<Uuid, GitMergeRequestDAO>>,
    pub(crate) git_review_threads: RwLock<HashMap<Uuid, GitReviewThreadDAO>>,
    pub(crate) git_review_comments: RwLock<HashMap<Uuid, GitReviewCommentDAO>>,
    pub(crate) git_merge_request_checks: RwLock<HashMap<Uuid, GitMergeRequestCheckDAO>>,
    pub(crate) git_merge_request_diffs: RwLock<HashMap<Uuid, GitMergeRequestDiffDAO>>,
    pub(crate) code_comments: RwLock<HashMap<Uuid, CodeCommentDAO>>,
    pub(crate) code_comment_replies: RwLock<HashMap<Uuid, CodeCommentReplyDAO>>,
    pub(crate) file_quality_scores: RwLock<HashMap<(Uuid, String, u8), u8>>,
    pub(crate) triggers: RwLock<Vec<Trigger>>,
    pub(crate) trigger_runs: RwLock<Vec<TriggerRun>>,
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
    /// The events an aggregate write recorded in the same step as its rows.
    ///
    /// `AccountRepository::insert` and `IssueRepository::add_comment` take the events of the
    /// write; the Postgres adapter inserts them in that write's transaction. This store has no
    /// durable log of its own, so it keeps them here, next to the rows they describe, for a
    /// test that wants to read what a write recorded. Task events are not here: they belong to
    /// the aggregate's operation history (`MemoryTasks::events`) because the dispatcher
    /// replays them.
    write_events: RwLock<Vec<DomainEvent>>,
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

    pub(crate) fn account_by_id(&self, id: Uuid) -> Option<Account> {
        self.accounts
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned()
    }

    pub fn project_count(&self) -> usize {
        self.projects.read().expect("lock poisoned").len()
    }

    /// The events the aggregate writes recorded, in the order the writes happened.
    pub fn write_events(&self) -> Vec<DomainEvent> {
        self.write_events.read().expect("lock poisoned").clone()
    }

    /// Record the events of a write that already stored its rows.
    pub(crate) fn append_write_events(&self, events: &[DomainEvent]) {
        if events.is_empty() {
            return;
        }
        self.write_events
            .write()
            .expect("lock poisoned")
            .extend_from_slice(events);
    }
}
