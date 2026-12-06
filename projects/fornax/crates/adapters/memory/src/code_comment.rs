//! In-memory code review comments.
//!
//! Lock order: `projects` -> `tasks` -> `code_comments` -> `code_comment_replies`, the order
//! `ProjectRepository::delete` clears these rows in. The author account is only ever read
//! (`account_by_id`), never written here: a write resolves it after taking its own lock, and
//! `thread_view` resolves it before reading `code_comment_replies` (and again while that read
//! guard is held), so it is not a link in that chain. A write re-checks the rows it points at
//! under that same critical section, the way Postgres' foreign keys would, and refuses an id
//! that is already stored - `code_comments` and `code_comment_replies` both have the id as
//! their primary key. The `check`s of `0088_code_comments.sql` are refused as well: `line >= 1`
//! and `author_kind in ('human', 'agent')` on both tables are `RepoError::Invalid`, and the
//! `resolved_by`/`closed_by` columns of a state change are `references accounts (id)` like the
//! author, so a missing account is `NotFound`. A value or a reference Postgres refuses is never
//! stored here either.

use crate::InMemoryStore;
use fornax_app::CodeCommentRepository;
use fornax_app::RepoError;
use fornax_domain::{
    CodeComment, CodeCommentAuthor, CodeCommentDAO, CodeCommentReply, CodeCommentReplyDAO,
    CodeCommentScope, CodeCommentState,
};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait::async_trait]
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
        //
        // Two values of the row are `check`s rather than keys (`0088`): `line integer not null
        // check (line >= 1)` and `author_kind text not null check (author_kind in ('human',
        // 'agent'))`. Postgres refuses such a row with SQLSTATE 23514, which `map_write_error`
        // answers as `Invalid`; the same value is refused here with the same class before
        // anything is stored. Written without the check, `thread_view` read a thread anchored at
        // line 0, or written by a kind the service cannot produce, back unchanged.
        if comment.line == 0 {
            return Err(RepoError::Invalid(
                "code comment line must be at least 1".to_string(),
            ));
        }
        if !matches!(comment.author_kind.as_str(), "human" | "agent") {
            return Err(RepoError::Invalid(format!(
                "code comment author kind {}",
                comment.author_kind
            )));
        }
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
        //
        // `0088` holds `author_kind` on this table to the same two values as the comment's
        // (`check (author_kind in ('human', 'agent'))`); another kind is SQLSTATE 23514 there and
        // `Invalid` here, before the reply is stored.
        if !matches!(reply.author_kind.as_str(), "human" | "agent") {
            return Err(RepoError::Invalid(format!(
                "code comment reply author kind {}",
                reply.author_kind
            )));
        }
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
    /// `map_write_error` answers a missing account as `RepoError::NotFound`; this store refuses
    /// the same actor the same way, before it changes the comment.
    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        // `code_comments.resolved_by` and `.closed_by` are `references accounts (id)` (`0088`),
        // so the audit columns are only written for an account that is there: a state change by
        // a missing account is 23503 in Postgres (`map_write_error` -> `NotFound`) and is refused
        // here the same way, before the comment is touched, so a refused call changes nothing.
        // `open` clears both columns and stores no reference, so it needs no account.
        if !matches!(state, CodeCommentState::Open) && self.account_by_id(actor_id).is_none() {
            return Err(RepoError::NotFound);
        }
        let mut comments = self.code_comments.write().expect("lock poisoned");
        let comment = comments.get_mut(&id).ok_or(RepoError::NotFound)?;
        comment.state = state;
        comment.updated_at = at;
        // The cleanup is asymmetric on purpose: `open` clears only the resolved columns,
        // while `closed_by`/`closed_at` stay as they are. Postgres' `save_state` updates the
        // same four columns with `case when $2 = 'open' then null else resolved_by end` and
        // `case when $2 = 'closed' then $3 else closed_by end`, so a reopen there also keeps
        // the last close - the audit columns keep the most recent resolve or close, not only
        // the value that matches the current state.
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
    use fornax_app::{AccountRepository, ProjectRepository};
    use fornax_domain::{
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
            Project::new("Fornax", None, "git@example.com:test/repo.git", author.id).unwrap();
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

    /// `0088_code_comments.sql` refuses `line = 0` and an `author_kind` outside
    /// `('human', 'agent')`, and the reply table holds the same `check` on its author kind.
    ///
    /// The in-memory write copied both values through: a comment anchored at line 0, or written
    /// by a kind the service cannot produce, was stored and read back by `thread_view`
    /// unchanged, although Postgres refuses the row (SQLSTATE 23514 on the `check`). Here the
    /// refusal is `RepoError::Invalid`, the crate's answer for a value the schema's `check` does
    /// not allow (see `lib.rs`), and no row is stored.
    #[tokio::test]
    async fn a_line_outside_the_schema_and_an_unknown_author_kind_are_refused() {
        let (store, project, _task, author) = store_with_task().await;

        let mut zero_line = comment(project.id, author.id, "line 0");
        zero_line.line = 0;
        assert!(
            matches!(
                store.insert_comment(&zero_line).await,
                Err(RepoError::Invalid(_))
            ),
            "a comment anchored at line 0 was accepted"
        );

        let mut unknown_kind = comment(project.id, author.id, "robot author");
        unknown_kind.author_kind = "robot".to_string();
        assert!(
            matches!(
                store.insert_comment(&unknown_kind).await,
                Err(RepoError::Invalid(_))
            ),
            "a comment of an unknown author kind was accepted"
        );
        assert!(
            store.code_comments.read().unwrap().is_empty(),
            "a refused comment was stored"
        );

        let kept = comment(project.id, author.id, "kept");
        store.insert_comment(&kept).await.unwrap();
        let mut unknown_reply_kind = reply(kept.id, author.id, "robot reply");
        unknown_reply_kind.author_kind = "robot".to_string();
        assert!(
            matches!(
                store.insert_reply(&unknown_reply_kind).await,
                Err(RepoError::Invalid(_))
            ),
            "a reply of an unknown author kind was accepted"
        );
        assert!(
            store.code_comment_replies.read().unwrap().is_empty(),
            "the refused reply was stored"
        );
    }

    /// `code_comments.resolved_by` / `.closed_by` are `references accounts (id)` (`0088`).
    ///
    /// `save_state` wrote the acting account id into the column without looking, so a state
    /// change by an account that is not there left a reference Postgres refuses the write for.
    /// The whole call is refused here (`NotFound`) before the comment is touched, and a state
    /// change by a stored account still goes through.
    #[tokio::test]
    async fn a_state_needs_the_account_that_sets_it() {
        let (store, project, _task, author) = store_with_task().await;
        let comment = comment(project.id, author.id, "body");
        store.insert_comment(&comment).await.unwrap();
        let at = OffsetDateTime::now_utc();

        assert!(
            matches!(
                store
                    .save_state(comment.id, CodeCommentState::Resolved, Uuid::now_v7(), at)
                    .await,
                Err(RepoError::NotFound)
            ),
            "a state was set by an account that does not exist"
        );
        let stored = store.get_comment(comment.id).await.unwrap().unwrap();
        assert_eq!(stored.state, CodeCommentState::Open);
        assert_eq!(
            stored.resolved_by, None,
            "the refused write set resolved_by"
        );

        store
            .save_state(comment.id, CodeCommentState::Resolved, author.id, at)
            .await
            .expect("a state change by a stored account is accepted");
        let stored = store.get_comment(comment.id).await.unwrap().unwrap();
        assert_eq!(stored.state, CodeCommentState::Resolved);
        assert_eq!(stored.resolved_by, Some(author.id));
    }
}
