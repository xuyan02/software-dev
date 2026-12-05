//! Application layer: use cases and ports.
//!
//! The application layer orchestrates domain objects and talks to the outside
//! world only through traits declared here. It does not know whether storage is
//! Postgres or memory, whether events go to Kafka or an in-process channel.
//!
//! # What is public
//!
//! The module tree is the boundary: each module owns its ports, commands and use
//! cases, and callers name them through that module. The explicit re-exports
//! below are the crate's public contract - the types other crates actually
//! depend on. Everything else stays reachable only through its module, so a new
//! `pub` item inside a module no longer widens the crate's API by accident, and
//! a rename inside a module no longer breaks an unrelated crate.

pub mod account_service;
pub mod agent_admin;
pub mod arche_merge;
pub mod auth;
pub mod auth_service;
pub mod code_comment;
pub mod commands;
pub mod error;
pub mod file_quality;
pub mod git_merge_request;
pub mod issue_service;
pub mod ports;
pub mod project_service;
pub mod quality_service;
pub mod task;
pub mod task_relation;
pub mod trigger;
pub mod workflow;

// The ports and the commands that cross the layer boundary: adapters implement the
// ports, the API layer builds the commands. These two modules are the crate's
// declared contract, so their items are re-exported as a group; everything else is
// named individually.
pub use code_comment::*;
pub use commands::*;
pub use file_quality::*;
pub use ports::*;

pub use account_service::{AccountService, AccountUseCases};
pub use agent_admin::AgentAdminUseCases;
pub use arche_merge::{
    ArcheGateway, ArcheGatewayError, CreateArcheMergeRequest, MergeRequestHead,
    MergeRequestRepository, MergeRequestService,
};
pub use auth::{hash_password, hash_token, new_session_token};
pub use auth_service::{AuthService, AuthUseCases, LoginResult};
pub use error::{EventError, RepoError, ServiceError};
pub use git_merge_request::{
    AddGitMergeRequestCheck, CreateGitMergeRequest, CreateGitReviewThread, DeliveryOutcome,
    GitDelivery, GitMergeRequestRepository, GitMergeRequestService,
};
pub use issue_service::{IssueService, IssueUseCases};
pub use project_service::{ProjectDetail, ProjectService, ProjectUseCases};
pub use quality_service::{QualityService, QualityUseCases};
pub use task::{
    NewTask, SpawnTask, TaskActorRow, TaskCommand, TaskCommentRow, TaskDependencyRow,
    TaskDispatchError, TaskDispatcher, TaskFilter, TaskListRow, TaskRepository, TaskService,
    TaskUseCases, TaskViewer,
};
pub use task_relation::{
    BindOutcome, BindResult, TaskRelationRepository, TaskRelationService, TaskRelationUseCases,
};
pub use trigger::{
    CreateTrigger, TriggerRepository, TriggerService, TriggerUseCases, UpdateTrigger,
};
pub use workflow::{
    DraftSaveOutcome, DraftSaved, PublishOutcome, WorkflowCatalog, WorkflowDefinitionRow,
    WorkflowLookup, WorkflowPublished, WorkflowRepository, WorkflowService, WorkflowUseCases,
    WorkflowVersionRow,
};
