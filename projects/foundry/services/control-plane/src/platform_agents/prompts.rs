//! The tool sets the platform templates are built from.
//!
//! System prompts live next to the agent graphs, in `agents/prompts`.

pub(crate) const DEVELOPMENT_PLANNER_TOOLS: &[&str] = &[
    "development_pool_batch",
    "code",
    "task_spawn_children",
    "task_add_link",
    "task_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

pub(crate) const DEVELOPMENT_CHECKER_TOOLS: &[&str] = &[
    "code",
    "task_get",
    "task_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "issue_get",
    "issue_transition",
    "issue_comment",
    "issue_create",
    "issue_list",
];

pub(crate) const ISSUE_TRIAGE_TOOLS: &[&str] = &[
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "issue_triage_batch",
    "issue_triage_result",
    "issue_comment",
    "issue_transition",
    "task_create_follow_up",
];

pub(crate) const CODE_TASK_REVIEW_TOOLS: &[&str] = &[
    "task_operation",
    "code",
    "project",
    "issue_get",
    "issue_comment",
    "issue_create",
    "issue_list",
    "task_get",
    "task_comment",
    "task_history",
];

pub(crate) const CODE_TASK_DEVELOPER_TOOLS: &[&str] = &[
    "shell",
    "code",
    "git_merge_request",
    "project",
    "issue_get",
    "issue_comment",
    "issue_list",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
];

pub(crate) const CODE_TASK_MR_TOOLS: &[&str] = &[
    "git_merge_request",
    "project",
    "task_get",
    "task_allowed_operations",
    "task_operation",
];

pub(crate) const CODE_TASK_MERGER_TOOLS: &[&str] = &[
    "git_merge_request",
    "task_get",
    "task_allowed_operations",
    "task_operation",
];

pub(crate) const CODE_FULL_REVIEW_TOOLS: &[&str] = &[
    "task_operation",
    "code",
    "project",
    "issue_get",
    "issue_comment",
    "issue_create",
    "issue_list",
    "task_get",
];
