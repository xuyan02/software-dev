//! In-memory Issue/Task and comment/Task relations.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{RepoError, TaskRelationRepository};
use foundry_domain::{CodeCommentTaskRelation, IssueTaskRelation};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl TaskRelationRepository for InMemoryStore {
    async fn bind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let project_id = {
            let issues = self.issues.read().expect("lock poisoned");
            issues.get(&issue_id).map(|issue| issue.project_id)
        }
        .ok_or(RepoError::NotFound)?;
        let task_project = self
            .tasks
            .read()
            .expect("lock poisoned")
            .project_of(task_id)
            .ok_or(RepoError::NotFound)?;
        if project_id != task_project {
            return Err(RepoError::NotFound);
        }
        let mut relations = self.issue_task_relations.write().expect("lock poisoned");
        if relations
            .iter()
            .any(|relation| relation.issue_id == issue_id && relation.released_at.is_none())
        {
            return Err(RepoError::Duplicate(format!("issue {issue_id}")));
        }
        relations.push(IssueTaskRelation {
            id: Uuid::now_v7(),
            issue_id,
            task_id,
            created_at: at,
            released_at: None,
        });
        Ok(())
    }

    async fn unbind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let mut relations = self.issue_task_relations.write().expect("lock poisoned");
        for relation in relations.iter_mut() {
            if relation.issue_id == issue_id
                && relation.task_id == task_id
                && relation.released_at.is_none()
            {
                relation.released_at = Some(at);
            }
        }
        Ok(())
    }

    async fn bind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let project_id = {
            let comments = self.code_comments.read().expect("lock poisoned");
            comments.get(&comment_id).map(|comment| comment.project_id)
        }
        .ok_or(RepoError::NotFound)?;
        let task_project = self
            .tasks
            .read()
            .expect("lock poisoned")
            .project_of(task_id)
            .ok_or(RepoError::NotFound)?;
        if project_id != task_project {
            return Err(RepoError::NotFound);
        }
        let mut relations = self
            .code_comment_task_relations
            .write()
            .expect("lock poisoned");
        if relations
            .iter()
            .any(|relation| relation.comment_id == comment_id && relation.released_at.is_none())
        {
            return Err(RepoError::Duplicate(format!("comment {comment_id}")));
        }
        relations.push(CodeCommentTaskRelation {
            id: Uuid::now_v7(),
            comment_id,
            task_id,
            created_at: at,
            released_at: None,
        });
        Ok(())
    }

    async fn unbind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let mut relations = self
            .code_comment_task_relations
            .write()
            .expect("lock poisoned");
        for relation in relations.iter_mut() {
            if relation.comment_id == comment_id
                && relation.task_id == task_id
                && relation.released_at.is_none()
            {
                relation.released_at = Some(at);
            }
        }
        Ok(())
    }

    async fn release_task(&self, task_id: Uuid, at: OffsetDateTime) -> Result<(), RepoError> {
        for relation in self
            .issue_task_relations
            .write()
            .expect("lock poisoned")
            .iter_mut()
        {
            if relation.task_id == task_id && relation.released_at.is_none() {
                relation.released_at = Some(at);
            }
        }
        for relation in self
            .code_comment_task_relations
            .write()
            .expect("lock poisoned")
            .iter_mut()
        {
            if relation.task_id == task_id && relation.released_at.is_none() {
                relation.released_at = Some(at);
            }
        }
        Ok(())
    }

    async fn task_issue_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError> {
        let mut rows: Vec<IssueTaskRelation> = self
            .issue_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.task_id == task_id)
            .cloned()
            .collect();
        rows.sort_by_key(|relation| std::cmp::Reverse(relation.created_at));
        Ok(rows)
    }

    async fn task_comment_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError> {
        let mut rows: Vec<CodeCommentTaskRelation> = self
            .code_comment_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.task_id == task_id)
            .cloned()
            .collect();
        rows.sort_by_key(|relation| std::cmp::Reverse(relation.created_at));
        Ok(rows)
    }

    async fn issue_task_relations(
        &self,
        issue_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError> {
        let mut rows: Vec<IssueTaskRelation> = self
            .issue_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.issue_id == issue_id)
            .cloned()
            .collect();
        rows.sort_by_key(|relation| std::cmp::Reverse(relation.created_at));
        Ok(rows)
    }

    async fn comment_task_relations(
        &self,
        comment_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError> {
        let mut rows: Vec<CodeCommentTaskRelation> = self
            .code_comment_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.comment_id == comment_id)
            .cloned()
            .collect();
        rows.sort_by_key(|relation| std::cmp::Reverse(relation.created_at));
        Ok(rows)
    }

    async fn active_issue_ids(&self, project_id: Uuid) -> Result<Vec<Uuid>, RepoError> {
        let issues = self.issues.read().expect("lock poisoned");
        let ids: Vec<Uuid> = self
            .issue_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.released_at.is_none())
            .filter(|relation| {
                issues
                    .get(&relation.issue_id)
                    .is_some_and(|issue| issue.project_id == project_id)
            })
            .map(|relation| relation.issue_id)
            .collect();
        Ok(ids)
    }
}
