//! Projects, members and the console's project forms.

use super::parse::*;
use super::text::*;

use foundry_app::{
    AddProjectMemberByHandle, CreateProject, SetMemberIdentity, SetProjectMemberRole, UpdateProject,
};
use foundry_domain::{CapsuleProfile, ProjectRole, ProjectStatus, WorkflowId};
use serde::Deserialize;
// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Git repository this project works on. Required.
    pub git_repository: String,
    #[serde(default)]
    pub git_branch: Option<String>,
    pub root_workflow_id: String,
}

impl CreateProjectRequest {
    pub fn into_command(self) -> CreateProject {
        CreateProject {
            name: self.name,
            description: self.description,
            git_repository: self.git_repository.trim().to_string(),
            git_branch: self.git_branch,
            root_workflow_id: WorkflowId::new(self.root_workflow_id),
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateProjectRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub status: Option<ProjectStatus>,
    #[serde(default)]
    pub skip_human_review: Option<bool>,
    #[serde(default)]
    pub development_concurrency: Option<u32>,
    #[serde(default)]
    pub test_capsule: Option<CapsuleProfile>,
    /// Fill the addresses that 0042/0043 added for projects created before them.
    #[serde(default)]
    pub arche_url: Option<String>,
    #[serde(default)]
    pub git_repository: Option<String>,
}

impl UpdateProjectRequest {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateProject {
        UpdateProject {
            id,
            name: self.name,
            description: self.description,
            git_branch: self.git_branch,
            status: self.status,
            skip_human_review: self.skip_human_review,
            development_concurrency: self.development_concurrency,
            test_capsule: self.test_capsule,
            arche_url: self.arche_url,
            git_repository: self.git_repository,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AddMemberRequest {
    pub handle: String,
    pub role: ProjectRole,
}

impl AddMemberRequest {
    pub fn into_command(self, project_id: uuid::Uuid) -> AddProjectMemberByHandle {
        AddProjectMemberByHandle {
            project_id,
            handle: self.handle,
            role: self.role,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SetMemberRoleRequest {
    pub role: ProjectRole,
}

impl SetMemberRoleRequest {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        account_id: uuid::Uuid,
    ) -> SetProjectMemberRole {
        SetProjectMemberRole {
            project_id,
            account_id,
            role: self.role,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SetMemberIdentityRequest {
    pub enabled: bool,
}
impl SetMemberIdentityRequest {
    pub fn into_command(self, project_id: uuid::Uuid, identity: String) -> SetMemberIdentity {
        SetMemberIdentity {
            project_id,
            identity,
            enabled: self.enabled,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct NewProjectForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub git_repository: String,
    #[serde(default)]
    pub git_branch: String,
    #[serde(default)]
    pub root_workflow_id: String,
}

impl NewProjectForm {
    pub fn into_command(self) -> CreateProject {
        CreateProject {
            name: self.name.trim().to_string(),
            description: optional_text(&self.description),
            git_repository: self.git_repository.trim().to_string(),
            git_branch: optional_text(&self.git_branch),
            root_workflow_id: WorkflowId::new(self.root_workflow_id.trim()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProjectUpdateForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub git_branch: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub skip_human_review: bool,
    /// Empty keeps the current value; the form always submits the number.
    #[serde(default)]
    pub development_concurrency: String,
    #[serde(default)]
    pub test_capsule: String,
    #[serde(default)]
    pub arche_url: String,
    #[serde(default)]
    pub git_repository: String,
}

impl ProjectUpdateForm {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateProject {
        UpdateProject {
            id,
            name: (!self.name.trim().is_empty()).then(|| self.name.trim().to_string()),
            description: Some(optional_text(&self.description)),
            git_branch: optional_text(&self.git_branch),
            status: if self.status.is_empty() {
                None
            } else {
                Some(parse_project_status(&self.status))
            },
            skip_human_review: Some(self.skip_human_review),
            development_concurrency: self.development_concurrency.trim().parse().ok(),
            test_capsule: self.test_capsule.trim().parse().ok(),
            arche_url: optional_text(&self.arche_url),
            git_repository: optional_text(&self.git_repository),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AddMemberForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub role: String,
}

impl AddMemberForm {
    pub fn into_command(self, project_id: uuid::Uuid) -> AddProjectMemberByHandle {
        AddProjectMemberByHandle {
            project_id,
            handle: self.handle.trim().to_string(),
            role: parse_project_role(&self.role),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct MemberRoleForm {
    #[serde(default)]
    pub role: String,
}

impl MemberRoleForm {
    pub fn into_command(
        self,
        project_id: uuid::Uuid,
        account_id: uuid::Uuid,
    ) -> SetProjectMemberRole {
        SetProjectMemberRole {
            project_id,
            account_id,
            role: parse_project_role(&self.role),
        }
    }
}
