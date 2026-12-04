//! In-memory task links.

use async_trait::async_trait;
use foundry_app::{RepoError, TaskLinkRepository};
use foundry_domain::{TaskLink, TaskLinkKind};
use std::collections::HashMap;
use uuid::Uuid;

use crate::InMemoryStore;

#[derive(Default)]
pub(crate) struct MemoryTaskLinks {
    links: Vec<TaskLink>,
    /// `task_id` -> positions in `links`, the index the Postgres schema has as
    /// `task_links_task_idx (task_id, created_at, id)` (`migrations/0013_task_links.sql`).
    ///
    /// `insert_link` used to compare the new link against every link in the store, and that
    /// write runs while the `tasks` write lock is held (`process_partition` stores a
    /// partition's links), so the cost of one partition was paid by every other project's
    /// writers. `list`/`get`/`delete`/`activate_task_issue_links` scanned the same vector, and
    /// the table only shrinks when a project is deleted.
    by_task: HashMap<Uuid, Vec<usize>>,
    /// `(kind, target_id)` -> positions in `links`: the lookup `list_by_target`,
    /// `deactivate_issue_links` and the handoff write need, and the read side of
    /// `task_links_target_uidx` (`0013`).
    by_target: HashMap<(TaskLinkKind, Uuid), Vec<usize>>,
}

impl MemoryTaskLinks {
    /// The links of one task.
    pub(crate) fn of_task(&self, task_id: Uuid) -> impl Iterator<Item = &TaskLink> {
        self.positions_of_task(task_id)
            .into_iter()
            .filter_map(|position| self.links.get(position))
    }

    /// The links that point at one target.
    pub(crate) fn of_target(
        &self,
        kind: TaskLinkKind,
        target_id: Uuid,
    ) -> impl Iterator<Item = &TaskLink> {
        self.positions_of_target(kind, target_id)
            .into_iter()
            .filter_map(|position| self.links.get(position))
    }

    fn positions_of_task(&self, task_id: Uuid) -> Vec<usize> {
        self.by_task.get(&task_id).cloned().unwrap_or_default()
    }

    fn positions_of_target(&self, kind: TaskLinkKind, target_id: Uuid) -> Vec<usize> {
        self.by_target
            .get(&(kind, target_id))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn insert_link(&mut self, link: &TaskLink) -> Result<(), RepoError> {
        let duplicate = self.of_task(link.task_id).any(|existing| {
            existing.kind == link.kind
                && existing.relation == link.relation
                && match (existing.target_id, link.target_id) {
                    (Some(left), Some(right)) => left == right,
                    (None, None) => existing.url == link.url,
                    _ => false,
                }
        });
        if duplicate {
            return Err(RepoError::Duplicate(format!(
                "task link on {}",
                link.task_id
            )));
        }
        let position = self.links.len();
        self.links.push(link.clone());
        self.by_task.entry(link.task_id).or_default().push(position);
        if let Some(target_id) = link.target_id {
            self.by_target
                .entry((link.kind, target_id))
                .or_default()
                .push(position);
        }
        Ok(())
    }

    /// Remove one link. Positions after it shift, so the indexes are rebuilt from the
    /// compacted vector; removals happen once per delete, not per write.
    pub(crate) fn remove(&mut self, task_id: Uuid, link_id: Uuid) -> bool {
        let before = self.links.len();
        self.links
            .retain(|link| !(link.task_id == task_id && link.id == link_id));
        let removed = self.links.len() != before;
        if removed {
            self.reindex();
        }
        removed
    }

    fn reindex(&mut self) {
        self.by_task.clear();
        self.by_target.clear();
        for (position, link) in self.links.iter().enumerate() {
            self.by_task.entry(link.task_id).or_default().push(position);
            if let Some(target_id) = link.target_id {
                self.by_target
                    .entry((link.kind, target_id))
                    .or_default()
                    .push(position);
            }
        }
    }

    pub(crate) fn delete_tasks(&mut self, task_ids: &[Uuid]) {
        let before = self.links.len();
        self.links.retain(|link| !task_ids.contains(&link.task_id));
        if self.links.len() != before {
            self.reindex();
        }
    }

    /// Mark every link of one issue inactive. Only the rows pointing at that issue are
    /// touched: the index names them, instead of walking every link in the store.
    pub(crate) fn deactivate_issue(&mut self, target_id: Uuid) {
        for position in self.positions_of_target(TaskLinkKind::Issue, target_id) {
            if let Some(link) = self.links.get_mut(position) {
                link.active = false;
            }
        }
    }
}

#[async_trait]
impl TaskLinkRepository for InMemoryStore {
    async fn list(&self, task_id: Uuid) -> Result<Vec<TaskLink>, RepoError> {
        Ok(self
            .task_links
            .read()
            .expect("lock poisoned")
            .of_task(task_id)
            .cloned()
            .collect())
    }

    async fn list_by_target(
        &self,
        kind: TaskLinkKind,
        target_id: Uuid,
    ) -> Result<Vec<TaskLink>, RepoError> {
        Ok(self
            .task_links
            .read()
            .expect("lock poisoned")
            .of_target(kind, target_id)
            .cloned()
            .collect())
    }

    async fn get(&self, task_id: Uuid, link_id: Uuid) -> Result<Option<TaskLink>, RepoError> {
        Ok(self
            .task_links
            .read()
            .expect("lock poisoned")
            .of_task(task_id)
            .find(|link| link.id == link_id)
            .cloned())
    }

    async fn insert(&self, link: &TaskLink) -> Result<(), RepoError> {
        self.task_links
            .write()
            .expect("lock poisoned")
            .insert_link(link)
    }

    async fn delete(&self, task_id: Uuid, link_id: Uuid) -> Result<(), RepoError> {
        if self
            .task_links
            .write()
            .expect("lock poisoned")
            .remove(task_id, link_id)
        {
            Ok(())
        } else {
            Err(RepoError::NotFound)
        }
    }

    async fn deactivate_issue_links(&self, target_id: Uuid) -> Result<(), RepoError> {
        self.task_links
            .write()
            .expect("lock poisoned")
            .deactivate_issue(target_id);
        Ok(())
    }

    async fn insert_replacing_issue_handler(&self, link: &TaskLink) -> Result<(), RepoError> {
        let mut links = self.task_links.write().expect("lock poisoned");
        // Both steps are one write: the Postgres adapter does them in a single
        // transaction. Deactivating the old handler and then failing to insert left the
        // caller with an error and the issue without an active handler at all, and the
        // two adapters answered the same request differently. Only the rows this write
        // changed are remembered for the rollback - copying the whole table for it made a
        // handoff cost O(every link in the store).
        let changed = link
            .target_id
            .map(|target_id| {
                links
                    .positions_of_target(TaskLinkKind::Issue, target_id)
                    .into_iter()
                    .filter_map(|position| links.links[position].active.then_some(position))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(target_id) = link.target_id {
            for position in links.positions_of_target(TaskLinkKind::Issue, target_id) {
                links.links[position].active = false;
            }
        }
        if let Err(error) = links.insert_link(link) {
            for position in changed {
                links.links[position].active = true;
            }
            return Err(error);
        }
        Ok(())
    }

    async fn activate_task_issue_links(&self, task_id: Uuid) -> Result<(), RepoError> {
        // One issue has at most one active handler - `task_links_issue_active_uidx`
        // (`0057_task_link_active.sql`) says so in the database, and the Postgres adapter
        // keeps to it by activating only the newest row of the task for each issue. Marking
        // every row of the task active did the opposite: a task that links one issue twice
        // (a second relation on the same target is legal, `0013`) made two rows active, so
        // `linked_issue_tasks` answered two "current" handlers for one issue and the same
        // data written through Postgres could not be produced here.
        //
        // The store's indexes name both sets this needs - the task's rows and each target's
        // rows - so one call touches this task's links and the handful of links pointing at
        // the same issues, instead of every link in every project.
        let mut links = self.task_links.write().expect("lock poisoned");
        let mut targets = links
            .of_task(task_id)
            .filter(|link| link.kind == TaskLinkKind::Issue)
            .filter_map(|link| link.target_id)
            .collect::<Vec<_>>();
        targets.sort_unstable();
        targets.dedup();
        for target_id in targets {
            // The row this task keeps for the issue: the newest one it has for it. Ties
            // (same timestamp) are broken by id, like the Postgres `order by created_at
            // desc, id desc`.
            let winner = links
                .of_task(task_id)
                .filter(|link| {
                    link.kind == TaskLinkKind::Issue && link.target_id == Some(target_id)
                })
                .max_by_key(|link| (link.created_at, link.id))
                .map(|link| link.id);
            for position in links.positions_of_target(TaskLinkKind::Issue, target_id) {
                let id = links.links[position].id;
                links.links[position].active = Some(id) == winner;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_domain::{Actor, TaskLink, TaskLinkRelation};
    use serde_json::Value;
    use time::OffsetDateTime;

    fn link(task_id: Uuid, issue_id: Uuid, active: bool) -> TaskLink {
        TaskLink {
            id: Uuid::now_v7(),
            task_id,
            kind: TaskLinkKind::Issue,
            target_id: Some(issue_id),
            url: None,
            title: "Issue".to_string(),
            relation: TaskLinkRelation::References,
            active,
            created_by: Actor::System,
            created_at: OffsetDateTime::now_utc(),
            metadata: Value::Null,
        }
    }

    #[tokio::test]
    async fn handoff_keeps_one_active_issue_link_and_keeps_history() {
        let store = InMemoryStore::new();
        let issue_id = Uuid::now_v7();
        let first_task = Uuid::now_v7();
        let second_task = Uuid::now_v7();
        store
            .insert(&link(first_task, issue_id, true))
            .await
            .unwrap();
        store
            .insert(&link(second_task, issue_id, false))
            .await
            .unwrap();

        store.activate_task_issue_links(second_task).await.unwrap();

        let links = store
            .list_by_target(TaskLinkKind::Issue, issue_id)
            .await
            .unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links.iter().filter(|link| link.active).count(), 1);
        assert!(
            links
                .iter()
                .find(|link| link.task_id == second_task)
                .unwrap()
                .active
        );
        assert!(
            !links
                .iter()
                .find(|link| link.task_id == first_task)
                .unwrap()
                .active
        );
    }
}
