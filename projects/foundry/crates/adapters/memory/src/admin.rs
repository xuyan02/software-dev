//! The managed-agent surface, which the in-memory adapter does not implement.
//!
//! `MemoryAgentAdmin` answers empty results and refuses to create an agent: the real management
//! plane is Postgres plus the control-plane supervisor (`services/control-plane`). It is a
//! separate module so the no-op surface is not read as part of the persisted state - it holds
//! none.

use foundry_app::{AgentAdminUseCases, ServiceError};
use foundry_domain::{
    Actor, AgentDefinition, AgentOverview, AgentTemplateView, AssignAgentToTask,
    CreateAgentFromTemplate, ReadyTaskView,
};
use uuid::Uuid;

/// The in-memory adapter keeps no managed-agent state. Tests use this no-op;
/// the real management plane is Postgres + the control-plane supervisor.
#[derive(Default)]
pub struct MemoryAgentAdmin;

#[async_trait::async_trait]
impl AgentAdminUseCases for MemoryAgentAdmin {
    async fn overview(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<AgentOverview, ServiceError> {
        Ok(AgentOverview::default())
    }

    async fn agents(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<Vec<AgentDefinition>, ServiceError> {
        Ok(Vec::new())
    }

    async fn definition(&self, _actor: Actor, _id: Uuid) -> Result<AgentDefinition, ServiceError> {
        Err(ServiceError::Forbidden(
            "agent dispatch is not available in the memory adapter".to_string(),
        ))
    }

    async fn ready_tasks(
        &self,
        _actor: Actor,
        _project_id: Option<Uuid>,
    ) -> Result<Vec<ReadyTaskView>, ServiceError> {
        Ok(Vec::new())
    }

    async fn ensure_project_dispatcher(&self, _project_id: Uuid) {}

    async fn templates(
        &self,
        _actor: Actor,
        _role: Option<String>,
    ) -> Result<Vec<AgentTemplateView>, ServiceError> {
        Ok(Vec::new())
    }

    async fn create_from_template(
        &self,
        _actor: Actor,
        _command: CreateAgentFromTemplate,
    ) -> Result<AgentDefinition, ServiceError> {
        Err(ServiceError::Forbidden(
            "agent dispatch is not available in the memory adapter".to_string(),
        ))
    }

    async fn assign_task(
        &self,
        _actor: Actor,
        _command: AssignAgentToTask,
    ) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn start(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn stop(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn restart(&self, _actor: Actor, _id: Uuid) -> Result<(), ServiceError> {
        Ok(())
    }
}
