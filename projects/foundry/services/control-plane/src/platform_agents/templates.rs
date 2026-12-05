//! The platform's agents for the current workflow set, declared once so that
//! provisioning and reconciliation read the same table.

use super::prompts::*;
use std::sync::LazyLock;

/// A platform agent template. Templates are code-owned; users cannot edit
/// them.
pub struct PlatformTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub role: &'static str,
    pub description: &'static str,
    pub system_prompt: String,
    pub tools: &'static [&'static str],
    pub shell: bool,
    pub skills: &'static [&'static str],
}

pub(crate) static TEMPLATES: LazyLock<Vec<PlatformTemplate>> = LazyLock::new(|| {
    vec![
        PlatformTemplate {
            id: "triage-classifier",
            name: "Issue Classifier",
            role: "triage:classifier",
            description: "Triages pending Issues and moves actionable ones to the development pool",
            system_prompt: String::new(),
            tools: ISSUE_TRIAGE_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "development-iteration-inspector",
            name: "Development Iteration Inspector",
            role: "development_iteration:inspector",
            description: "Polls the development pool and main-branch comments every ten minutes",
            system_prompt: String::new(),
            tools: &[
                "project",
                "development_pool_batch",
                "code",
                "shell",
                "task_operation",
            ],
            shell: true,
            skills: &[],
        },
        PlatformTemplate {
            id: "development-iteration-planner",
            name: "Development Iteration Planner",
            role: "development_iteration:planner",
            description: "Plans a development round, creates code_develop children and links Issues",
            system_prompt: String::new(),
            tools: DEVELOPMENT_PLANNER_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "development-iteration-checker",
            name: "Development Iteration Checker",
            role: "development_iteration:checker",
            description: "Verifies the round's development tasks with the code tool",
            system_prompt: String::new(),
            tools: DEVELOPMENT_CHECKER_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-task-mr-creator",
            name: "Code Task MR Creator",
            role: "code_develop:task_merge_request_creator",
            description: "Creates or refreshes the task branch and merge request",
            system_prompt: String::new(),
            tools: CODE_TASK_MR_TOOLS,
            shell: false,
            skills: &[],
        },
        PlatformTemplate {
            id: "code-task-developer",
            name: "Code Task Developer",
            role: "code_develop:task_developer",
            description: "Implements the task plan, tests it and resolves task comments",
            system_prompt: String::new(),
            tools: CODE_TASK_DEVELOPER_TOOLS,
            shell: true,
            skills: &[],
        },
        PlatformTemplate {
            id: "code-task-merger",
            name: "Code Task Merger",
            role: "code_develop:task_merger",
            description: "Merges an approved task merge request",
            system_prompt: String::new(),
            tools: CODE_TASK_MERGER_TOOLS,
            shell: false,
            skills: &[],
        },
        PlatformTemplate {
            id: "code-task-l1-reviewer",
            name: "Code Task L1 Reviewer",
            role: "code_develop:reviewer_l1",
            description: "Reviews task-scoped functional completeness and usability",
            system_prompt: String::new(),
            tools: CODE_TASK_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-task-l2-reviewer",
            name: "Code Task L2 Reviewer",
            role: "code_develop:reviewer_l2",
            description: "Reviews task-scoped main-path coverage",
            system_prompt: String::new(),
            tools: CODE_TASK_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-task-l3-reviewer",
            name: "Code Task L3 Reviewer",
            role: "code_develop:reviewer_l3",
            description: "Reviews task-scoped completeness and implementation quality",
            system_prompt: String::new(),
            tools: CODE_TASK_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-task-l4-reviewer",
            name: "Code Task L4 Reviewer",
            role: "code_develop:reviewer_l4",
            description: "Reviews task-scoped style and consistency",
            system_prompt: String::new(),
            tools: CODE_TASK_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-task-resolver",
            name: "Code Task Resolver",
            role: "code_develop:resolver",
            description: "Resolves task-scoped code review comments after merge",
            system_prompt: String::new(),
            tools: CODE_TASK_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-full-l1-reviewer",
            name: "Code Full L1 Reviewer",
            role: "code_review_l1_full:reviewer",
            description: "Reviews functional completeness and usability across the whole repository",
            system_prompt: String::new(),
            tools: CODE_FULL_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-full-l2-reviewer",
            name: "Code Full L2 Reviewer",
            role: "code_review_l2_full:reviewer",
            description: "Reviews main-path coverage across the whole repository",
            system_prompt: String::new(),
            tools: CODE_FULL_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-full-l3-reviewer",
            name: "Code Full L3 Reviewer",
            role: "code_review_l3_full:reviewer",
            description: "Reviews completeness and implementation quality across the whole repository",
            system_prompt: String::new(),
            tools: CODE_FULL_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
        PlatformTemplate {
            id: "code-full-l4-reviewer",
            name: "Code Full L4 Reviewer",
            role: "code_review_l4_full:reviewer",
            description: "Reviews style and consistency across the whole repository",
            system_prompt: String::new(),
            tools: CODE_FULL_REVIEW_TOOLS,
            shell: false,
            skills: &["issue-loop"],
        },
    ]
});

pub fn templates() -> &'static [PlatformTemplate] {
    TEMPLATES.as_slice()
}

#[cfg(test)]
pub fn template(id: &str) -> Option<&'static PlatformTemplate> {
    TEMPLATES.iter().find(|template| template.id == id)
}

/// Looks up a template by id and role.
pub fn template_for_role(id: &str, role: &str) -> Option<&'static PlatformTemplate> {
    TEMPLATES
        .iter()
        .find(|template| template.id == id && template.role == role)
}
