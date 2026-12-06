//! In-memory code review comments.
//!
//! Lock order: `projects` -> `tasks` -> `code_comments` -> `code_comment_replies`, the order
//! `ProjectRepository::delete` clears these rows in. The author account is only ever read
//! (`account_by_id`), never written here: a write resolves it after taking its own lock, and
//! `thread_view` resolves it before reading `code_comment_replies` (and again while that read
//! guard is held), so it is not a link in that chain. A write re-checks the rows it points at
//! under that same critical section, the way Postgres' foreign keys would, and refuses an id
//! that is already stored - `code_comments` and `code_comment_replies` both have the id as
//! their primary key.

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
        // The rows this one points at are foreign keys in Postgres
        // (`migrations/0088_code_comments.sql`: `project_id ... references projects (id) on
        // delete cascade`, `task_id ... references tasks (id) on delete cascade`,
        // `author_id ... references accounts (id)`), so they are re-checked under the critical
        // section that stores the comment, in the crate's `projects` -> `tasks` ->
        // `code_comments` order (the order `ProjectRepository::delete` takes its locks in).
        // Written without the checks, a comment could point at a project or a task that a
        // delete had already removed: the delete never runs twice, so nothing reclaims the
        // row, and neither read path checks for a live project - `get_thread` reads by comment
        // id, `list_project_threads` filters on `project_id` alone - so the comment of a
        // deleted project stayed readable (which is why `ProjectRepository::delete` clears
        // `code_comments` too). The author is the other half: a thread whose account is
        // missing is skipped by the read paths instead (the accounts join of `thread_view`).
        //
        // The project and the task are two independent keys, though. 0088 declares
        // `project_id references projects (id)` and `task_id references tasks (id)`
        // separately and never ties the task's own `project_id` to the comment's, so Postgres
        // stores a comment filed under one project that sits on a task of another. This
        // adapter must not be stricter than that: `CodeCommentService::create` passes both ids
        // through unchanged, so refusing the pair here would answer 409 where Postgres answers
        // 200 - and would hide a mismatch Postgres keeps.
        //
        // The id is a primary key there too: a second `insert_comment` with an id that is
        // already stored must not silently replace the comment (body, author, audit columns)
        // of the first one, so it is refused as `Duplicate`, the same error the Postgres
        // adapter maps SQLSTATE 23505 to.
        //
        // A missing row is refused as `RepoError::NotFound` (404) here, and Postgres answers
        // the same write the same way: `map_write_error` maps the 23503 foreign-key violation
        // to `NotFound`, so both adapters answer 404.
        let projects = self.projects.read().expect("lock poisoned");
        let tasks = self.tasks.read().expect("lock poisoned");
        let mut comments = self.code_comments.write().expect("lock poisoned");
        if !projects.contains_key(&comment.project_id) {
            return Err(RepoError::NotFound);
        }
        if !tasks.contains(comment.task_id) {
            return Err(RepoError::NotFound);
        }
        if self.account_by_id(comment.author_id).is_none() {
            return Err(RepoError::NotFound);
        }
        if comments.contains_key(&comment.id) {
            return Err(RepoError::Duplicate(format!("code comment {}", comment.id)));
        }
        comments.insert(comment.id, comment.clone());
        Ok(())
    }

    async fn insert_reply(&self, reply: &CodeCommentReplyDAO) -> Result<(), RepoError> {
        // `code_comment_replies.comment_id ... references code_comments (id) on delete
        // cascade` and `author_id ... references accounts (id)`: a reply to a comment that is
        // not there is a row no read path can reach (`thread_view` collects replies by their
        // comment), so it is refused instead of stored. The id is a primary key as well; a
        // second reply with the same id is `Duplicate`, not an overwrite. A missing comment or
        // author is `NotFound` here, and Postgres' 23503 mapping answers it the same way - see
        // the note in `insert_comment` above.
        let comments = self.code_comments.read().expect("lock poisoned");
        let mut replies = self.code_comment_replies.write().expect("lock poisoned");
        if !comments.contains_key(&reply.comment_id) {
            return Err(RepoError::NotFound);
        }
        if self.account_by_id(reply.author_id).is_none() {
            return Err(RepoError::NotFound);
        }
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
        Ok(comments
            .into_iter()
            .filter_map(|comment| self.thread_view(comment))
            .collect())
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
        Ok(comments
            .into_iter()
            .filter_map(|comment| self.thread_view(comment))
            .collect())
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
        Ok(self.thread_view(comment))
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

    /// `resolved_by` and `closed_by` are `references accounts (id)` in Postgres, where
    /// `map_write_error` answers a missing account as `RepoError::NotFound`; this store records
    /// the actor id it is given instead. The crate contract lists this foreign key among the
    /// ones this adapter does not re-check yet.
    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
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
    /// One comment with its author and replies, or `None` when the author account is gone.
    ///
    /// Postgres reads a thread through `join accounts a on a.id = c.author_id`
    /// (`postgres/src/code_comment.rs`), so a comment whose author row is missing is not part
    /// of the answer - the rest of the page still is. Returning an error here made one such
    /// row fail the whole `code comments` listing with a 500, and the state was reachable
    /// because a comment could be stored against an author that was not in the store. The same
    /// join applies to the replies: one with a missing author is left out, not fatal.
    fn thread_view(&self, comment: CodeCommentDAO) -> Option<CodeComment> {
        let author = self.comment_author(comment.author_id)?;
        let mut replies: Vec<CodeCommentReply> = self
            .code_comment_replies
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|reply| reply.comment_id == comment.id)
            .filter_map(|reply| {
                Some(CodeCommentReply {
                    id: reply.id,
                    comment_id: reply.comment_id,
                    author: self.comment_author(reply.author_id)?,
                    body: reply.body.clone(),
                    created_at: reply.created_at,
                })
            })
            .collect();
        replies.sort_by_key(|reply| reply.created_at);
        Some(CodeComment {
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

    fn comment_author(&self, id: Uuid) -> Option<CodeCommentAuthor> {
        let account = self.account_by_id(id)?;
        Some(CodeCommentAuthor {
            id: account.id,
            handle: account.handle,
            display_name: account.display_name,
            kind: account.kind.as_str().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use foundry_app::{AccountRepository, ProjectRepository};
    use foundry_domain::{
        Account, AccountKind, AccountRole, CodeCommentState, Project, TaskDAO, WorkflowId,
    };
    use time::OffsetDateTime;

    fn account(handle: &str) -> Account {
        Account::new(
            handle,
            handle,
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap()
    }

    /// A store holding one account, the project it owns and the project's root task.
    async fn store_with_task() -> (InMemoryStore, Project, TaskDAO, Account) {
        let store = InMemoryStore::new();
        let author = account("reviewer");
        AccountRepository::insert(&store, &author, &[])
            .await
            .unwrap();
        let project =
            Project::new("Foundry", None, "git@example.com:test/repo.git", author.id).unwrap();
        let task = TaskDAO::new(
            project.id,
            None,
            WorkflowId::new("development_iteration"),
            1,
            "iteration".to_string(),
            OffsetDateTime::now_utc(),
        );
        ProjectRepository::insert_with_root(&store, &project, &task, &[])
            .await
            .unwrap();
        (store, project, task, author)
    }

    fn comment(project_id: Uuid, task_id: Uuid, author_id: Uuid, body: &str) -> CodeCommentDAO {
        let now = OffsetDateTime::now_utc();
        CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id,
            branch: "code/task-1".to_string(),
            path: "src/login.rs".to_string(),
            line: 12,
            commit: "b".repeat(64),
            body: body.to_string(),
            author_id,
            author_kind: "human".to_string(),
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

    fn reply(comment_id: Uuid, author_id: Uuid, body: &str) -> CodeCommentReplyDAO {
        CodeCommentReplyDAO {
            id: Uuid::now_v7(),
            comment_id,
            author_id,
            author_kind: "human".to_string(),
            body: body.to_string(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    /// A comment is written with the rows it points at checked, like Postgres' foreign keys.
    ///
    /// `code_comments.project_id references projects (id)`, `task_id references tasks (id)` and
    /// `author_id references accounts (id)` (`migrations/0088_code_comments.sql`): a write that
    /// names a row that is not there is an error there and stores nothing, and here it used to
    /// store a comment that outlived the project or task it named (no path reclaims it, and
    /// `get_thread`/`list_project_threads` still return it).
    #[tokio::test]
    async fn a_comment_is_not_stored_against_a_project_a_task_or_an_author_that_is_gone() {
        let (store, project, task, author) = store_with_task().await;

        let missing_project = comment(Uuid::now_v7(), task.id, author.id, "no project");
        assert!(matches!(
            store.insert_comment(&missing_project).await,
            Err(RepoError::NotFound)
        ));

        let missing_task = comment(project.id, Uuid::now_v7(), author.id, "no task");
        assert!(matches!(
            store.insert_comment(&missing_task).await,
            Err(RepoError::NotFound)
        ));

        let missing_author = comment(project.id, task.id, Uuid::now_v7(), "no author");
        assert!(matches!(
            store.insert_comment(&missing_author).await,
            Err(RepoError::NotFound)
        ));

        assert!(
            store.code_comments.read().unwrap().is_empty(),
            "a comment that named a missing project, task or author was stored"
        );
    }

    /// A second comment with a stored id is `Duplicate`, not a silent overwrite.
    ///
    /// `code_comments.id` is a primary key; Postgres answers the duplicate with SQLSTATE 23505
    /// (`RepoError::Duplicate`) and keeps the first row. `HashMap::insert` replaced it -
    /// body, author and audit columns of a real review comment included - and reported success.
    #[tokio::test]
    async fn two_comments_cannot_share_an_id() {
        let (store, project, task, author) = store_with_task().await;
        let first = comment(project.id, task.id, author.id, "first body");
        store.insert_comment(&first).await.unwrap();

        let mut second = first.clone();
        second.body = "second body".to_string();
        assert!(matches!(
            store.insert_comment(&second).await,
            Err(RepoError::Duplicate(_))
        ));
        let stored = store.get_comment(first.id).await.unwrap().unwrap();
        assert_eq!(stored.body, "first body");
    }

    /// A reply names a comment that exists, and its id is a primary key.
    ///
    /// `code_comment_replies.comment_id ... references code_comments (id)`: a reply to a comment
    /// that is not there was stored and then never read, because `thread_view` collects replies
    /// by their comment id. A duplicate reply id silently replaced the stored reply.
    #[tokio::test]
    async fn a_reply_needs_a_comment_that_exists_and_a_fresh_id() {
        let (store, project, task, author) = store_with_task().await;
        let orphan = reply(Uuid::now_v7(), author.id, "no such comment");
        assert!(matches!(
            store.insert_reply(&orphan).await,
            Err(RepoError::NotFound)
        ));

        let comment = comment(project.id, task.id, author.id, "body");
        store.insert_comment(&comment).await.unwrap();
        let first = reply(comment.id, author.id, "first reply");
        store.insert_reply(&first).await.unwrap();
        let mut second = first.clone();
        second.body = "second reply".to_string();
        assert!(matches!(
            store.insert_reply(&second).await,
            Err(RepoError::Duplicate(_))
        ));

        assert_eq!(store.code_comment_replies.read().unwrap().len(), 1);
    }

    /// One comment whose author account is gone does not fail the whole listing.
    ///
    /// Postgres reads a thread through `join accounts a on a.id = c.author_id`, so the row is
    /// simply not part of the answer and the other comments of the task still are. Returning a
    /// `Backend` error here turned the listing (and every `get_thread` of another comment's
    /// page) into a 500 because of one row.
    #[tokio::test]
    async fn a_comment_whose_author_is_gone_is_skipped_instead_of_failing_the_listing() {
        let (store, project, task, author) = store_with_task().await;
        let gone = account("gone");
        AccountRepository::insert(&store, &gone, &[]).await.unwrap();

        let kept = comment(project.id, task.id, author.id, "kept");
        store.insert_comment(&kept).await.unwrap();
        let dangling = comment(project.id, task.id, gone.id, "author is gone");
        store.insert_comment(&dangling).await.unwrap();
        store
            .insert_reply(&reply(kept.id, gone.id, "reply by a gone author"))
            .await
            .unwrap();

        // The account row disappears; the comment still points at it.
        store
            .accounts
            .write()
            .expect("lock poisoned")
            .remove(&gone.id);

        let threads = store
            .list_threads(task.id, author.id, None, None, None, CodeCommentScope::All)
            .await
            .expect("one comment with a missing author fails the whole listing");
        assert_eq!(
            threads.len(),
            1,
            "the comment with a missing author is listed"
        );
        let kept_thread = threads
            .iter()
            .find(|thread| thread.id == kept.id)
            .expect("the kept comment was dropped from the listing");
        assert!(
            kept_thread.replies.is_empty(),
            "a reply whose author is gone is shown"
        );

        assert!(
            store.get_thread(dangling.id).await.unwrap().is_none(),
            "a comment whose author is gone is returned as a thread"
        );
        assert_eq!(
            store
                .list_project_threads(project.id, "code/task-1", None, None)
                .await
                .unwrap()
                .len(),
            1,
            "the project listing does not hold exactly the kept comment"
        );
    }

    /// The comment's project and its task are two separate foreign keys, as in Postgres.
    ///
    /// `migrations/0088_code_comments.sql` declares `project_id references projects (id)` and
    /// `task_id references tasks (id)` independently, and nothing ties the task's own
    /// `project_id` to the comment's: Postgres stores a comment filed under one project that
    /// sits on a task of another. Refusing that pair here made this adapter stricter than the
    /// one it mirrors (`CodeCommentService::create` passes both ids straight through, so
    /// memory answered 409 where Postgres answered 200). What the task key does carry is the
    /// cascade: deleting the project the task lives in takes the comment too.
    #[tokio::test]
    async fn a_comment_on_a_task_of_another_project_is_stored_and_cascades_with_that_task() {
        let (store, project, _task, author) = store_with_task().await;
        let other_project =
            Project::new("Other", None, "git@example.com:test/other.git", author.id).unwrap();
        ProjectRepository::insert(&store, &other_project)
            .await
            .unwrap();
        let other_task = TaskDAO::new(
            other_project.id,
            None,
            WorkflowId::new("development_iteration"),
            1,
            "other iteration".to_string(),
            OffsetDateTime::now_utc(),
        );
        {
            let (projects, mut tasks) = store.lock_project_tasks();
            InMemoryStore::write_task(&projects, &mut tasks, &other_task, &[], &[]).unwrap();
        }

        // A comment of `project` on a task of `other_project`: both rows exist, so Postgres
        // stores it and this adapter has to store it as well.
        let cross_project = comment(
            project.id,
            other_task.id,
            author.id,
            "another project's task",
        );
        store
            .insert_comment(&cross_project)
            .await
            .expect("a comment on another project's task is a pair Postgres accepts");
        assert!(
            store.get_thread(cross_project.id).await.unwrap().is_some(),
            "the stored comment is not readable"
        );

        // `code_comments.task_id ... references tasks (id) on delete cascade`: deleting the
        // project the task lives in drops the comment, although the comment's own project
        // stays.
        ProjectRepository::delete(&store, other_project.id, other_project.version)
            .await
            .expect("the other project is deleted");
        assert!(
            store.get_thread(cross_project.id).await.unwrap().is_none(),
            "a comment on a deleted task stayed readable"
        );
        assert!(
            store.projects.read().unwrap().contains_key(&project.id),
            "deleting the other project also deleted this one"
        );
        assert!(
            store
                .list_project_threads(project.id, "code/task-1", None, None)
                .await
                .unwrap()
                .is_empty(),
            "the comment of the deleted task is still listed under its own project"
        );
    }
}
