#![recursion_limit = "512"]

//! Foundry's agent runtime.
//!
//! Foundry owns its agent definitions, prompts, tools and business integration.
//! Model messages, providers, tool execution and the LLM tool loop come from
//! `graph-agent`.

pub mod arche_prepare;
pub mod arche_upload;
pub mod artifact;
pub mod codesummary;
pub mod context;
pub mod design_baseline;
pub mod deterministic;
pub mod error;
pub mod eval;
pub mod file;
pub mod foundry;
pub mod foundry_dispatch;
pub mod foundry_issue;
pub mod foundry_merge_request;
pub mod foundry_project;
pub mod foundry_task_tools;
pub mod image;
pub mod interaction;
pub mod interaction_design;
pub mod interaction_merge_request;
pub mod interaction_review_decision;
pub mod mcp;
pub mod prompts;
pub mod requirement_content_review;
pub mod requirement_definition_review;
pub mod requirement_merge_request;
pub mod requirement_review_decision;
pub mod requirement_style_review;
pub mod requirements_analysis;
pub mod runtime;
pub mod sandbox;
pub mod shell;
pub mod skills;
pub mod tool;
pub mod tools;
pub mod ui_design;
pub mod ui_design_merge_request;
pub mod workspace;

pub use arche_prepare::*;
pub use arche_upload::*;
pub use artifact::*;
pub use context::*;
pub use deterministic::*;
pub use error::*;
pub use eval::*;
pub use file::*;
pub use foundry::*;
pub use foundry_dispatch::*;
pub use foundry_issue::*;
pub use foundry_merge_request::*;
pub use foundry_project::*;
pub use foundry_task_tools::*;
pub use image::*;
pub use interaction::*;
pub use interaction_design::{
    InteractionDesignAgent, InteractionDesignVerifyNode, InteractionReviewAgent,
    InteractionReviewKind, run_design as run_interaction_design,
    run_review as run_interaction_review,
};
pub use interaction_merge_request::run as run_interaction_merge_request;
pub use interaction_review_decision::*;
pub use mcp::*;
pub use prompts::*;
pub use requirement_content_review::{
    RequirementContentReviewAgent, run as run_requirement_content_review,
};
pub use requirement_definition_review::{
    RequirementDefinitionReviewAgent, run as run_requirement_definition_review,
};
pub use requirement_merge_request::run as run_requirement_merge_request;
pub use requirement_review_decision::*;
pub use requirement_style_review::{StyleReviewAgent, run as run_style_review};
pub use requirements_analysis::{
    RequirementAnalysisAgent, RequirementAnalysisVerifyNode, TaskCompleteNode,
    run as run_requirement_analysis,
};
pub use runtime::*;
pub use sandbox::*;
pub use shell::*;
pub use skills::*;
pub use tool::*;
pub use tools::*;
pub use ui_design::*;
pub use workspace::*;
