//! In-memory code review comments.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::CodeCommentRepository;
use foundry_app::RepoError;
use foundry_domain::{
    CodeComment, CodeCommentAuthor, CodeCommentDAO, CodeCommentReply, CodeCommentReplyDAO,
    CodeCommentScope, CodeCommentState,
};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl CodeCommentRepository for InMemoryStore {
    async fn insert_comment(&self, comment: &CodeCommentDAO) -> Result<(), RepoError> {
        // `migrations/0088_code_comments.sql` makes every row this one names a foreign key -
        // `project_id references projects (id)`, `task_id references tasks (id)` and
        // `author_id`, `resolved_by`, `closed_by` all `references accounts (id)` - so Postgres
        // rejects a comment whose project, task or one of those accounts is missing, and
        // rejects a second `id`. This store has no foreign keys or primary keys, so the same
        // rows are re-checked here, under the same critical section that stores the comment,
        // in the `projects` -> `tasks` -> `accounts` -> `code_comments` order the other writers
        // use (`ProjectRepository::delete` takes `projects` then `tasks` before it reaches this
        // table). `resolved_by` / `closed_by` are part of the contract even though
        // `CodeCommentService::create` stores `None` in both: a caller that restores or imports
        // a comment keeps its resolution, and Postgres would answer that write for a missing
        // account exactly as it answers a missing author.
        //
        // Without the checks a comment on a missing task was stored and could never be read
        // back (`list_threads` filters by `task_id`), and one with a missing author made
        // `list_threads` fail with a backend error - a 500 for a request whose input was
        // wrong, where Postgres answers the same write with a foreign-key error.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&comment.project_id) {
            return Err(RepoError::NotFound);
        }
        let tasks = self.tasks.read().expect("lock poisoned");
        if !tasks.contains(comment.task_id) {
            return Err(RepoError::NotFound);
        }
        let accounts = self.accounts.read().expect("lock poisoned");
        if !accounts.contains_key(&comment.author_id) {
            return Err(RepoError::NotFound);
        }
        // Only `Some(..)` names an account; `None` is the state `create` writes and is always
        // accepted, the same way Postgres treats a null foreign-key column.
        for actor in [comment.resolved_by, comment.closed_by]
            .into_iter()
            .flatten()
        {
            if !accounts.contains_key(&actor) {
                return Err(RepoError::NotFound);
            }
        }
        let mut comments = self.code_comments.write().expect("lock poisoned");
        if comments.contains_key(&comment.id) {
            return Err(RepoError::Duplicate(format!("code comment {}", comment.id)));
        }
        comments.insert(comment.id, comment.clone());
        Ok(())
    }

    async fn insert_reply(&self, reply: &CodeCommentReplyDAO) -> Result<(), RepoError> {
        // `code_comment_replies.comment_id references code_comments (id) on delete cascade`
        // and `author_id references accounts (id)`: both are re-checked under the write that
        // stores the reply, in the `accounts` -> `code_comments` -> `code_comment_replies`
        // order the comment writers use: `insert_comment` takes the first two, this call
        // continues with `code_comment_replies`. A reply whose comment had been deleted would
        // otherwise stay in the store, counted by nothing (`thread_view` looks replies up by
        // comment id) and never removed. `id` is the primary key there, so a second reply with
        // the same id is a `Duplicate`.
        let accounts = self.accounts.read().expect("lock poisoned");
        if !accounts.contains_key(&reply.author_id) {
            return Err(RepoError::NotFound);
        }
        let comments = self.code_comments.read().expect("lock poisoned");
        if !comments.contains_key(&reply.comment_id) {
            return Err(RepoError::NotFound);
        }
        let mut replies = self.code_comment_replies.write().expect("lock poisoned");
        if replies.contains_key(&reply.id) {
            return Err(RepoError::Duplicate(format!(
                "code comment reply {}",
                reply.id
            )));
        }
        replies.insert(reply.id, reply.clone());
        Ok(())
    }

    async fn get_comment(&self, id: Uuid) -> Result<Option<CodeCommentDAO>, RepoError> {
        Ok(self
            .code_comments
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    async fn list_threads(
        &self,
        task_id: Uuid,
        viewer_id: Uuid,
        path: Option<&str>,
        branch: Option<&str>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, RepoError> {
        let replies: Vec<CodeCommentReplyDAO> = self
            .code_comment_replies
            .read()
            .expect("lock poisoned")
            .values()
            .cloned()
            .collect();
        let mut comments: Vec<CodeCommentDAO> = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|comment| comment.task_id == task_id)
            .filter(|comment| path.is_none_or(|path| comment.path == path))
            .filter(|comment| branch.is_none_or(|branch| comment.branch == branch))
            .filter(|comment| state.is_none_or(|state| comment.state == state))
            .filter(|comment| match scope {
                CodeCommentScope::All => true,
                CodeCommentScope::Mine => comment.author_id == viewer_id,
                CodeCommentScope::Related => {
                    comment.author_id == viewer_id
                        || comment.resolved_by == Some(viewer_id)
                        || comment.closed_by == Some(viewer_id)
                        || replies.iter().any(|reply| {
                            reply.comment_id == comment.id && reply.author_id == viewer_id
                        })
                }
            })
            .cloned()
            .collect();
        comments.sort_by_key(|comment| comment.created_at);
        comments
            .into_iter()
            .map(|comment| self.thread_view(comment))
            .collect()
    }

    async fn list_project_threads(
        &self,
        project_id: Uuid,
        branch: &str,
        path: Option<&str>,
        state: Option<CodeCommentState>,
    ) -> Result<Vec<CodeComment>, RepoError> {
        let mut comments: Vec<CodeCommentDAO> = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|comment| comment.project_id == project_id && comment.branch == branch)
            .filter(|comment| path.is_none_or(|path| comment.path == path))
            .filter(|comment| state.is_none_or(|state| comment.state == state))
            .cloned()
            .collect();
        comments.sort_by_key(|comment| comment.created_at);
        comments
            .into_iter()
            .map(|comment| self.thread_view(comment))
            .collect()
    }

    async fn get_thread(&self, id: Uuid) -> Result<Option<CodeComment>, RepoError> {
        let Some(comment) = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned()
        else {
            return Ok(None);
        };
        self.thread_view(comment).map(Some)
    }

    async fn update_anchor(
        &self,
        id: Uuid,
        path: &str,
        line: u32,
        commit: &str,
        outdated: bool,
    ) -> Result<bool, RepoError> {
        let mut comments = self.code_comments.write().expect("lock poisoned");
        let Some(comment) = comments.get_mut(&id) else {
            return Ok(false);
        };
        comment.path = path.to_string();
        comment.line = line;
        comment.commit = commit.to_string();
        comment.outdated = outdated;
        comment.updated_at = OffsetDateTime::now_utc();
        Ok(true)
    }

    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        // `code_comments.resolved_by` and `closed_by` are `references accounts (id)` too
        // (`0088_code_comments.sql`), but only `resolved` and `closed` write the actor into
        // one of them: Postgres binds the same id for `open` and stores it in no column, so a
        // change to `open` - what `CodeCommentService::reopen` does - succeeds even when the
        // actor's row is gone. The two states that do record the actor are refused for an
        // unknown one with `NotFound`, the answer `map_write_error` gives the same
        // foreign-key error.
        //
        // Lock order: `accounts` before `code_comments`, never the reverse - the order
        // `insert_comment` takes the same two locks in. Only one guard is held at a time
        // here: the account check is over before the write starts.
        if !matches!(state, CodeCommentState::Open) {
            let accounts = self.accounts.read().expect("lock poisoned");
            if !accounts.contains_key(&actor_id) {
                return Err(RepoError::NotFound);
            }
        }
        let mut comments = self.code_comments.write().expect("lock poisoned");
        let comment = comments.get_mut(&id).ok_or(RepoError::NotFound)?;
        comment.state = state;
        comment.updated_at = at;
        match state {
            CodeCommentState::Resolved => {
                comment.resolved_by = Some(actor_id);
                comment.resolved_at = Some(at);
            }
            CodeCommentState::Closed => {
                comment.closed_by = Some(actor_id);
                comment.closed_at = Some(at);
            }
            CodeCommentState::Open => {
                comment.resolved_by = None;
                comment.resolved_at = None;
            }
        }
        Ok(())
    }
}

impl InMemoryStore {
    fn thread_view(&self, comment: CodeCommentDAO) -> Result<CodeComment, RepoError> {
        let author = self.comment_author(comment.author_id)?;
        // The reply rows are copied out under one read guard, and their authors are resolved
        // after it is dropped: the author lookup takes `accounts`, and holding
        // `code_comment_replies` while taking it would be the reverse of the order
        // `insert_reply` takes the same two locks in, which is how a reply write and a
        // thread read deadlock. `accounts` first, then `code_comments`, then
        // `code_comment_replies` is the order `insert_comment` / `insert_reply` take them in.
        let mut stored: Vec<CodeCommentReplyDAO> = self
            .code_comment_replies
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|reply| reply.comment_id == comment.id)
            .cloned()
            .collect();
        stored.sort_by_key(|reply| reply.created_at);
        let replies: Vec<CodeCommentReply> = stored
            .into_iter()
            .map(|reply| {
                Ok(CodeCommentReply {
                    id: reply.id,
                    comment_id: reply.comment_id,
                    author: self.comment_author(reply.author_id)?,
                    body: reply.body,
                    created_at: reply.created_at,
                })
            })
            .collect::<Result<_, RepoError>>()?;
        Ok(CodeComment {
            id: comment.id,
            project_id: comment.project_id,
            task_id: comment.task_id,
            branch: comment.branch,
            path: comment.path,
            line: comment.line,
            commit: comment.commit,
            body: comment.body,
            author,
            state: comment.state,
            outdated: comment.outdated,
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            replies,
        })
    }

    fn comment_author(&self, id: Uuid) -> Result<CodeCommentAuthor, RepoError> {
        let account = self.account_by_id(id).ok_or_else(|| {
            RepoError::Backend(format!("comment author account {id} does not exist"))
        })?;
        Ok(CodeCommentAuthor {
            id: account.id,
            handle: account.handle,
            display_name: account.display_name,
            kind: account.kind.as_str().to_string(),
        })
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::InMemoryStore;
    use foundry_app::{AccountRepository, ProjectRepository, TaskRepository};
    use foundry_domain::{Account, AccountKind, AccountRole, Project, TaskDAO, WorkflowId};

    pub(crate) fn account(handle: &str) -> Account {
        Account::new(
            handle,
            handle,
            AccountKind::Agent,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap()
    }

    pub(crate) async fn store_with_task() -> (InMemoryStore, Project, TaskDAO, Account) {
        let store = InMemoryStore::new();
        let author = account("comment-author");
        AccountRepository::insert(&store, &author, &[])
            .await
            .unwrap();
        let project =
            Project::new("Foundry", None, "git@example.com:test/repo.git", author.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let task = TaskDAO::new(
            project.id,
            None,
            WorkflowId::new("code_develop"),
            1,
            "Review the change",
            OffsetDateTime::now_utc(),
        );
        TaskRepository::insert(&store, &task, &[], &[])
            .await
            .unwrap();
        (store, project, task, author)
    }

    pub(crate) fn draft_comment(
        project: &Project,
        task: &TaskDAO,
        author: &Account,
    ) -> CodeCommentDAO {
        let now = OffsetDateTime::now_utc();
        CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id: project.id,
            task_id: task.id,
            branch: "code/task".to_string(),
            path: "src/lib.rs".to_string(),
            line: 12,
            commit: "head".to_string(),
            body: "This branch needs a test".to_string(),
            author_id: author.id,
            author_kind: author.kind.as_str().to_string(),
            state: CodeCommentState::Open,
            outdated: false,
            created_at: now,
            updated_at: now,
            resolved_by: None,
            resolved_at: None,
            closed_by: None,
            closed_at: None,
        }
    }

    pub(crate) fn draft_reply(comment: &CodeCommentDAO, author: &Account) -> CodeCommentReplyDAO {
        CodeCommentReplyDAO {
            id: Uuid::now_v7(),
            comment_id: comment.id,
            author_id: author.id,
            author_kind: author.kind.as_str().to_string(),
            body: "Fixed".to_string(),
            created_at: OffsetDateTime::now_utc(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use foundry_app::CodeCommentRepository;

    /// `code_comments.author_id references accounts (id)`: Postgres rejects the write, and the
    /// reader used to turn the stored row into a backend error - a 500 for a bad request.
    #[tokio::test]
    async fn insert_comment_rejects_an_unknown_author() {
        let (store, project, task, _author) = store_with_task().await;
        let unknown = account("unknown-author");
        let mut comment = draft_comment(&project, &task, &unknown);

        let result = CodeCommentRepository::insert_comment(&store, &comment).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
        assert!(
            CodeCommentRepository::get_comment(&store, comment.id)
                .await
                .unwrap()
                .is_none()
        );

        comment.author_id = Uuid::now_v7();
        let result = CodeCommentRepository::insert_comment(&store, &comment).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
    }

    /// `code_comments.resolved_by` / `closed_by` are `references accounts (id)` too, and the
    /// insert writes whatever the DAO carries: a comment arriving already resolved or closed by
    /// an account this store does not have was stored with the dangling id, while Postgres
    /// refuses it and reports the missing row. `None` names no account and is accepted.
    #[tokio::test]
    async fn insert_comment_rejects_an_unknown_resolved_or_closed_actor() {
        let (store, project, task, author) = store_with_task().await;
        let unknown = Uuid::now_v7();

        let mut resolved = draft_comment(&project, &task, &author);
        resolved.state = CodeCommentState::Resolved;
        resolved.resolved_by = Some(unknown);
        let result = CodeCommentRepository::insert_comment(&store, &resolved).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
        assert!(
            CodeCommentRepository::get_comment(&store, resolved.id)
                .await
                .unwrap()
                .is_none()
        );

        let mut closed = draft_comment(&project, &task, &author);
        closed.state = CodeCommentState::Closed;
        closed.closed_by = Some(unknown);
        let result = CodeCommentRepository::insert_comment(&store, &closed).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
        assert!(
            CodeCommentRepository::get_comment(&store, closed.id)
                .await
                .unwrap()
                .is_none()
        );

        // A comment that names the same account in all three columns is the write `create`
        // makes minus the resolution: both foreign keys are satisfied.
        let mut known = draft_comment(&project, &task, &author);
        known.state = CodeCommentState::Closed;
        known.resolved_by = Some(author.id);
        known.closed_by = Some(author.id);
        CodeCommentRepository::insert_comment(&store, &known)
            .await
            .unwrap();
    }

    /// `code_comments.task_id references tasks (id)`: a comment on a missing task was stored
    /// and could never be read again (`list_threads` filters by `task_id`).
    #[tokio::test]
    async fn insert_comment_rejects_an_unknown_task_or_project() {
        let (store, project, task, author) = store_with_task().await;
        let mut comment = draft_comment(&project, &task, &author);
        comment.task_id = Uuid::now_v7();
        let result = CodeCommentRepository::insert_comment(&store, &comment).await;
        assert!(matches!(result, Err(RepoError::NotFound)));

        let mut comment = draft_comment(&project, &task, &author);
        comment.project_id = Uuid::now_v7();
        let result = CodeCommentRepository::insert_comment(&store, &comment).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
    }

    /// `code_comments.id` is the primary key; the Postgres adapter answers the second insert
    /// with `Duplicate`.
    #[tokio::test]
    async fn insert_comment_rejects_a_duplicate_id() {
        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();

        let result = CodeCommentRepository::insert_comment(&store, &comment).await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));
    }

    /// `code_comment_replies` cascades from the comment and points at the author: a reply to a
    /// missing comment stayed in the store, read and removed by nothing.
    #[tokio::test]
    async fn insert_reply_rejects_a_missing_comment_or_author() {
        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();

        let mut reply = draft_reply(&comment, &author);
        reply.comment_id = Uuid::now_v7();
        let result = CodeCommentRepository::insert_reply(&store, &reply).await;
        assert!(matches!(result, Err(RepoError::NotFound)));

        let mut reply = draft_reply(&comment, &author);
        reply.author_id = Uuid::now_v7();
        let result = CodeCommentRepository::insert_reply(&store, &reply).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
    }

    /// `code_comment_replies.id` is a primary key as well.
    #[tokio::test]
    async fn insert_reply_rejects_a_duplicate_id() {
        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();
        let reply = draft_reply(&comment, &author);
        CodeCommentRepository::insert_reply(&store, &reply)
            .await
            .unwrap();

        let result = CodeCommentRepository::insert_reply(&store, &reply).await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));
    }

    /// `code_comments.resolved_by` / `closed_by` are `references accounts (id)` as well
    /// (`0088_code_comments.sql`): Postgres refuses a state change whose actor is gone and
    /// `map_write_error` answers that key with `NotFound`. This store wrote the dangling id
    /// and reported success - a comment that `list_threads` then resolved through an account
    /// nobody could find again.
    #[tokio::test]
    async fn save_state_rejects_an_unknown_actor() {
        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();
        let now = OffsetDateTime::now_utc();

        let result = CodeCommentRepository::save_state(
            &store,
            comment.id,
            CodeCommentState::Resolved,
            Uuid::now_v7(),
            now,
        )
        .await;
        assert!(matches!(result, Err(RepoError::NotFound)));
        let stored = CodeCommentRepository::get_comment(&store, comment.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, CodeCommentState::Open);
        assert!(stored.resolved_by.is_none());

        CodeCommentRepository::save_state(
            &store,
            comment.id,
            CodeCommentState::Resolved,
            author.id,
            now,
        )
        .await
        .unwrap();
        let stored = CodeCommentRepository::get_comment(&store, comment.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.resolved_by, Some(author.id));
    }

    /// Only `resolved` and `closed` write the actor into `resolved_by` / `closed_by`: a change
    /// to `open` (what `CodeCommentService::reopen` does) stores it in no column, so Postgres
    /// accepts it even when the actor's row is gone. This store refused it before, which made
    /// a reopen that Postgres allowed fail; the answer has to be the same in both backends.
    #[tokio::test]
    async fn save_state_open_does_not_need_the_actor_row() {
        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();
        let now = OffsetDateTime::now_utc();
        CodeCommentRepository::save_state(
            &store,
            comment.id,
            CodeCommentState::Resolved,
            author.id,
            now,
        )
        .await
        .unwrap();

        CodeCommentRepository::save_state(
            &store,
            comment.id,
            CodeCommentState::Open,
            Uuid::now_v7(),
            now,
        )
        .await
        .unwrap();
        let stored = CodeCommentRepository::get_comment(&store, comment.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, CodeCommentState::Open);
        assert!(stored.resolved_by.is_none());
        assert!(stored.resolved_at.is_none());
    }

    /// `insert_reply` takes `accounts`, then `code_comments`, then `code_comment_replies`;
    /// `thread_view` copies the reply rows out under one read guard and resolves their authors
    /// after dropping it, so a thread read never holds `code_comment_replies` while it takes
    /// `accounts` - the reverse of the writer's order, where a reply write and a thread read
    /// could each wait for a lock the other held.
    ///
    /// The write and the read never meet in a single-threaded test, so this one runs them on
    /// four threads: two write fifty replies each, two read the thread. It fails if they do not
    /// all finish, if a write is refused, or if fewer replies are stored than were written - a
    /// write dropped by the locking would show up exactly that way.
    #[test]
    fn concurrent_reply_writes_and_thread_reads_do_not_deadlock() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (store, project, task, author) = runtime.block_on(store_with_task());
        let comment = draft_comment(&project, &task, &author);
        runtime
            .block_on(CodeCommentRepository::insert_comment(&store, &comment))
            .unwrap();
        let store = std::sync::Arc::new(store);
        let written = std::sync::Arc::new(AtomicUsize::new(0));
        let (finished, wait) = std::sync::mpsc::channel();
        for worker in 0..4 {
            let store = store.clone();
            let comment = comment.clone();
            let author = author.clone();
            let finished = finished.clone();
            let written = written.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                for _ in 0..50 {
                    if worker % 2 == 0 {
                        let reply = draft_reply(&comment, &author);
                        let result =
                            runtime.block_on(CodeCommentRepository::insert_reply(&*store, &reply));
                        assert!(result.is_ok(), "a reply write was refused: {result:?}");
                        written.fetch_add(1, Ordering::SeqCst);
                    } else {
                        runtime
                            .block_on(CodeCommentRepository::get_thread(&*store, comment.id))
                            .expect("a thread read failed");
                    }
                }
                let _ = finished.send(());
            });
        }
        for _ in 0..4 {
            wait.recv_timeout(std::time::Duration::from_secs(30))
                .expect("insert_reply and get_thread deadlocked on the two locks");
        }
        assert_eq!(written.load(Ordering::SeqCst), 100);
        assert_eq!(
            store
                .code_comment_replies
                .read()
                .expect("lock poisoned")
                .len(),
            100,
            "a reply write was lost"
        );
    }
}
