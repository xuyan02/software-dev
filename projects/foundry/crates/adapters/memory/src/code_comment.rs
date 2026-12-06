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
        // delete cascade`, `author_id ... references accounts (id)`), so they are re-checked
        // under the critical section that stores the comment, in the crate's
        // `projects` -> `code_comments` order (the order `ProjectRepository::delete` takes its
        // locks in). Written without the checks, a comment could point at a project that a
        // delete had already removed: the delete never runs twice, so nothing reclaims the
        // row, and neither read path checks for a live project - `get_thread` reads by comment
        // id, `list_threads` filters on `project_id` and `branch` - so the comment of a
        // deleted project stayed readable (which is why `ProjectRepository::delete` clears
        // `code_comments` too). The author is the other half: a thread whose account is
        // missing is skipped by the read paths instead (the accounts join of `thread_view`).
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
        let mut comments = self.code_comments.write().expect("lock poisoned");
        if !projects.contains_key(&comment.project_id) {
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
        project_id: Uuid,
        viewer_id: Uuid,
        branch: &str,
        path: Option<&str>,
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
        let bound: Vec<Uuid> = self
            .code_comment_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.released_at.is_none())
            .map(|relation| relation.comment_id)
            .collect();
        let mut comments: Vec<CodeCommentDAO> = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|comment| comment.project_id == project_id && comment.branch == branch)
            .filter(|comment| !bound.contains(&comment.id))
            .filter(|comment| path.is_none_or(|path| comment.path == path))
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
            branch: comment.branch,
            path: comment.path,
            line: comment.line,
            body: comment.body,
            author,
            state: comment.state,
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

    fn comment(project_id: Uuid, author_id: Uuid, body: &str) -> CodeCommentDAO {
        let now = OffsetDateTime::now_utc();
        CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            branch: "code/task-1".to_string(),
            path: "src/login.rs".to_string(),
            line: 12,
            body: body.to_string(),
            author_id,
            author_kind: "human".to_string(),
            state: CodeCommentState::Open,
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
    /// `code_comments.project_id references projects (id)` and `author_id references accounts
    /// (id)` (`migrations/0088_code_comments.sql`): a write that names a row that is not there
    /// is an error there and stores nothing, and here it used to store a comment that outlived
    /// the project it named (no path reclaims it, and `get_thread`/`list_threads` still return
    /// it).
    #[tokio::test]
    async fn a_comment_is_not_stored_against_a_project_or_an_author_that_is_gone() {
        let (store, project, _task, author) = store_with_task().await;

        let missing_project = comment(Uuid::now_v7(), author.id, "no project");
        assert!(matches!(
            store.insert_comment(&missing_project).await,
            Err(RepoError::NotFound)
        ));

        let missing_author = comment(project.id, Uuid::now_v7(), "no author");
        assert!(matches!(
            store.insert_comment(&missing_author).await,
            Err(RepoError::NotFound)
        ));

        assert!(
            store.code_comments.read().unwrap().is_empty(),
            "a comment that named a missing project or author was stored"
        );
    }

    /// A second comment with a stored id is `Duplicate`, not a silent overwrite.
    ///
    /// `code_comments.id` is a primary key; Postgres answers the duplicate with SQLSTATE 23505
    /// (`RepoError::Duplicate`) and keeps the first row. `HashMap::insert` replaced it -
    /// body, author and audit columns of a real review comment included - and reported success.
    #[tokio::test]
    async fn two_comments_cannot_share_an_id() {
        let (store, project, _task, author) = store_with_task().await;
        let first = comment(project.id, author.id, "first body");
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
        let (store, project, _task, author) = store_with_task().await;
        let orphan = reply(Uuid::now_v7(), author.id, "no such comment");
        assert!(matches!(
            store.insert_reply(&orphan).await,
            Err(RepoError::NotFound)
        ));

        let comment = comment(project.id, author.id, "body");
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
    /// simply not part of the answer and the other comments of the branch still are. Returning
    /// a `Backend` error here turned the listing (and every `get_thread` of another comment's
    /// page) into a 500 because of one row.
    #[tokio::test]
    async fn a_comment_whose_author_is_gone_is_skipped_instead_of_failing_the_listing() {
        let (store, project, _task, author) = store_with_task().await;
        let gone = account("gone");
        AccountRepository::insert(&store, &gone, &[]).await.unwrap();

        let kept = comment(project.id, author.id, "kept");
        store.insert_comment(&kept).await.unwrap();
        let dangling = comment(project.id, gone.id, "author is gone");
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
            .list_threads(
                project.id,
                author.id,
                "code/task-1",
                None,
                None,
                CodeCommentScope::All,
            )
            .await
            .expect("one comment with a missing author fails the whole listing");
        assert_eq!(
            threads.len(),
            1,
            "the listing does not hold only the kept comment"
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
    }
}
