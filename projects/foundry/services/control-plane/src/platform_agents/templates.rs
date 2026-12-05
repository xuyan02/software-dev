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

/// Review content: four levels, independent of the review scope.
const REVIEW_LEVELS: [&str; 4] = [
    "检查项目能否构建、启动并完整可用；没有编译错误、缺失依赖、启动即崩溃或不可用的功能路径。",
    "检查主路径是否完整、主用户旅程能否端到端完成；主路径没有占位实现、硬编码假数据、未接通接口或 TODO。",
    "检查承诺功能是否全部实现，错误/空/加载/超时/重试/取消/权限/并发/持久化/迁移/配置/日志等非基本路径是否补齐，每个函数是否最简、内聚、边界清晰、可测试。",
    "检查风格、命名、注释、formatter/linter 和项目内一致性；命名是否使用领域术语、注释是否解释为什么、公开契约是否清楚。",
];

/// Review scope: one task's MR, or the whole repository.
const TASK_REVIEW_SCOPE: &str = "只审查当前任务 MR 和 description 范围。只写本任务范围内的评论；范围外问题创建 Issue。用 code comments/comment 写评论，不修改代码。通过发送 review_l{level}:approved，打回发送 review_l{level}:rejected。";
const FULL_REVIEW_SCOPE: &str = "按评分轮换检查：先 code candidates limit=10；逐文件 code read 检查；每个可操作问题用 issue_create 创建 Issue。检查完当前批后用 code scores 回写 path/blob_sha；has_more=true 时用返回的 score 和最后 path 继续 candidates；全部批完成后 code prune_scores。不修改代码。完成发送 review:done，工具失败发送 review:failed。";

fn task_review_prompt(level: usize) -> String {
    format!(
        "你是 Foundry 的代码任务 L{level} 审查智能体。{}\n{}",
        REVIEW_LEVELS[level - 1],
        TASK_REVIEW_SCOPE.replace("{level}", &level.to_string())
    )
}

fn full_review_prompt(level: usize) -> String {
    format!(
        "你是 Foundry 的全仓 L{level} 审查智能体。{}\n{}",
        REVIEW_LEVELS[level - 1],
        FULL_REVIEW_SCOPE
    )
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
