//! Workflow catalog combining file-system definitions and database definitions.
//!
//! File definitions are platform-owned and use the reserved version range
//! [`foundry_domain::task::definition::files::FILE_VERSION_BASE`]. Database
//! definitions keep their existing versions. A pinned version therefore says
//! which source to ask without a schema change.

use async_trait::async_trait;
use foundry_app::{RepoError, WorkflowCatalog, WorkflowLookup};
use foundry_domain::task::definition::files;
use foundry_domain::{TaskWorkflow, WorkflowId, WorkflowOption, WorkflowOwner, WorkflowVersionRef};
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

pub struct CompositeWorkflowCatalog {
    database: Arc<dyn WorkflowCatalog>,
}

impl CompositeWorkflowCatalog {
    pub fn new(database: Arc<dyn WorkflowCatalog>) -> Self {
        Self { database }
    }
}

#[async_trait]
impl WorkflowCatalog for CompositeWorkflowCatalog {
    async fn pinned(
        &self,
        reference: &WorkflowVersionRef,
    ) -> Result<Option<Arc<dyn TaskWorkflow>>, RepoError> {
        if let Some(workflow) = files::get(reference.workflow_id.as_str(), reference.version) {
            return Ok(Some(workflow.workflow()));
        }
        self.database.pinned(reference).await
    }

    async fn latest_visible(
        &self,
        account_id: Option<Uuid>,
        workflow_id: &WorkflowId,
    ) -> Result<WorkflowLookup, RepoError> {
        if let Some(workflow) = files::latest(workflow_id.as_str()) {
            return Ok(WorkflowLookup::Published(WorkflowVersionRef {
                workflow_id: workflow_id.clone(),
                version: workflow.version,
            }));
        }
        self.database.latest_visible(account_id, workflow_id).await
    }

    async fn resolve_child(
        &self,
        parent: &WorkflowId,
        child: &WorkflowId,
    ) -> Result<Option<WorkflowVersionRef>, RepoError> {
        if files::contains(parent.as_str()) {
            if let Some(workflow) = files::latest(child.as_str()) {
                return Ok(Some(WorkflowVersionRef {
                    workflow_id: child.clone(),
                    version: workflow.version,
                }));
            }
            return Ok(match self.database.latest_visible(None, child).await? {
                WorkflowLookup::Published(reference) => Some(reference),
                WorkflowLookup::Unpublished(_) | WorkflowLookup::NotFound => None,
            });
        }
        self.database.resolve_child(parent, child).await
    }

    async fn root_candidates(&self, account_id: Uuid) -> Result<Vec<WorkflowOption>, RepoError> {
        let database = self.database.root_candidates(account_id).await?;
        let mut seen = database
            .iter()
            .map(|option| option.id.to_string())
            .collect::<HashSet<_>>();
        let mut options = Vec::new();

        for workflow in files::all() {
            if !foundry_domain::ENABLED_ROOT_WORKFLOWS.contains(&workflow.id.as_str()) {
                continue;
            }
            if !seen.insert(workflow.id.clone()) {
                continue;
            }
            options.push(WorkflowOption {
                id: WorkflowId::new(workflow.id),
                title: workflow.title,
                owner: WorkflowOwner::Platform,
            });
        }
        options.extend(database);
        options.sort_by(|left, right| left.title.cmp(&right.title).then(left.id.cmp(&right.id)));
        Ok(options)
    }
}
