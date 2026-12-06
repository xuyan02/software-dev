//! Workflow catalogue, drafts, publishing and layout.

use super::text::*;

use fornax_app::{CreateWorkflow, RenameWorkflow, SaveWorkflowDraft, WorkflowScope};
use fornax_domain::{WorkflowBody, WorkflowId, WorkflowVersionRef};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct CreateWorkflowRequest {
    pub title: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub copy_from: Option<WorkflowVersionRef>,
}

impl CreateWorkflowRequest {
    pub fn into_command(self) -> CreateWorkflow {
        CreateWorkflow {
            title: self.title,
            scope: parse_workflow_scope(self.scope.as_deref()),
            copy_from: self.copy_from,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RenameWorkflowRequest {
    pub title: String,
}

impl RenameWorkflowRequest {
    pub fn into_command(self, id: WorkflowId) -> RenameWorkflow {
        RenameWorkflow {
            id,
            title: self.title,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SaveDraftRequest {
    pub body: WorkflowBody,
    pub client_save_id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
pub struct ValidateWorkflowRequest {
    pub body: WorkflowBody,
}

/// HTML form for creating a workflow, optionally copied from a platform
/// version selected as `workflow_id@version`.
///
/// `scope` is `"platform"` for a platform workflow and anything else (including the empty
/// default) for an account workflow.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CreateWorkflowForm {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub copy_from: String,
}

impl CreateWorkflowForm {
    pub fn into_command(self) -> CreateWorkflow {
        CreateWorkflow {
            title: self.title.trim().to_string(),
            scope: parse_workflow_scope(optional_text(&self.scope).as_deref()),
            copy_from: parse_version_ref(&self.copy_from),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RenameWorkflowForm {
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PublishWorkflowForm {
    #[serde(default)]
    pub revision: String,
}

/// Map the form's `scope` value: `"platform"` becomes `Platform`, everything else `Account`.
///
/// The tolerant mappings in this module accept a wrong value instead of reporting it: `scope`
/// here (anything but `"platform"` becomes `Account`) and `parse_version_ref` below (a value
/// without `@` or with a non-numeric version is treated as "no copy source"). The form's
/// selects only submit values from these lists, so neither has an error path.
pub fn parse_workflow_scope(value: Option<&str>) -> WorkflowScope {
    match value {
        Some("platform") => WorkflowScope::Platform,
        _ => WorkflowScope::Account,
    }
}

/// Parses the console's `workflow_id@version` copy source select value.
pub fn parse_version_ref(value: &str) -> Option<WorkflowVersionRef> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let (workflow_id, version) = value.rsplit_once('@')?;
    Some(WorkflowVersionRef {
        workflow_id: WorkflowId::new(workflow_id),
        version: version.parse().ok()?,
    })
}

impl SaveDraftRequest {
    pub fn into_command(self, id: WorkflowId, expected_revision: u64) -> SaveWorkflowDraft {
        SaveWorkflowDraft {
            id,
            body: self.body,
            expected_revision,
            client_save_id: self.client_save_id,
        }
    }
}
