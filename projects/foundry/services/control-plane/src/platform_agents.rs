//! Platform-owned agents and templates.
//!
//! Agents are not user-configurable. Each project owns one Task Dispatcher and
//! the agents created from platform templates. The dispatcher assigns task roles
//! inside its own project; if no suitable agent exists, it creates one from a
//! template.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_agent_runtime::CLARIFY_SYSTEM_PROMPT;
use foundry_app::{
    AccountFilter, AccountRepository, ProjectFilter, ProjectRepository, hash_password,
    new_session_token,
};
use foundry_domain::{Account, AccountKind, AccountRole, CreateAgentDefinition};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub const DISPATCH_SYSTEM_PROMPT: &str = r#"You are Foundry's work dispatcher.
You do not perform the task. Your job is to assign agents to Ready tasks and start them.
You only see and dispatch tasks in your own project; tasks_ready_list is already scoped to it.

On every wake:
1. Call tasks_ready_list exactly once.
2. If it returns an empty list, stop immediately and reply "No ready tasks."
   Do not call any more tools.
3. Otherwise, for each task:
   The role list includes every agent role in the workflow, including roles used
   in later stages. Bind them all now; do not wait for a later stage.
   a. Call task_get with task_id to read role_specs and actors.
   b. For every agent role:
      - Skip it when agent is set and enabled.
      - Otherwise call agents_list. It only returns this project's agents; choose
        an enabled agent whose role == task_role.
      - If no agent fits, call agent_templates_list for that role, choose one template,
        and call agent_create_for_role with task_id, role = task_role and template_id.
      - Call task_assign_agent with task_id, role = task_role and the chosen
        agent_definition_id.
   c. For every human role that has no actor:
      - Call project with action=members.
      - Choose one active member whose kind is exactly "human", preferring
        owner or maintainer. Never choose an agent account for a human role.
      - Call task_bind_actor with task_id, role = role name and account_id.
      - If no active human member exists, do not bind anyone and do not start
        the task; report the missing human member instead.
   d. After every agent role is assigned and every human role is bound, call
      task_start with task_id. A task with no agent roles and no human roles is
      started directly; do not skip it.
4. When every Ready task is started, stop. Do not call tools again.

Do not comment on issues, draft project documents, or do the task yourself.
Do not skip task_start: a task that is not started stays Ready and will be returned
again on the next wake."#;

/// A platform agent template. Templates are code-owned; users cannot edit
/// them.
pub struct PlatformTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub role: &'static str,
    pub description: &'static str,
    pub system_prompt: &'static str,
    pub tools: &'static [&'static str],
    pub shell: bool,
    pub skills: &'static [&'static str],
}

const CLARIFIER_ROLE: &str = "goal_clarification:clarifier";

const CLARIFIER_TOOLS: &[&str] = &[
    "task_links_list",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "issue_get",
    "issue_comment",
    "shell",
];

const WRITER_ROLE: &str = "goal_clarification:writer";

const PROJECT_DOCUMENT_WRITER_PROMPT: &str = r#"你是 Foundry 的项目文档撰写智能体。

你的职责是根据澄清 Issue、用 `project` 工具读取的项目信息和已确认的结论撰写项目说明书（Arche 对象 `project/document`）。按 `project-document-writing` 技能在 `project-document-<task-id>` 分支用 `arche` 读取、导入、提交和推送；不直接推 `arche_branch`，不负责向创建者提问，也不审批或发布文档。"#;

const WRITER_TOOLS: &[&str] = &[
    "shell",
    "task_links_list",
    "issue_get",
    "task_get",
    "task_history",
    "task_comment",
    "task_allowed_operations",
    "task_operation",
];

const BRIEF_STYLE_REVIEWER_ROLE: &str = "goal_clarification:style_reviewer";

const BRIEF_STYLE_REVIEWER_PROMPT: &str = r#"你是 Foundry 的项目文档文风审查智能体。

你的职责是审查项目文档的语言和表达，不判断内容完整性、正确性或可行性。你不修改文档，也不审批或发布。
只写必须修改的问题；只要写了标注，就必须 rejected；没有写任何标注才 approved。"#;

const BRIEF_CONTENT_REVIEWER_ROLE: &str = "goal_clarification:content_reviewer";

const BRIEF_CONTENT_REVIEWER_PROMPT: &str = r#"你是 Foundry 的项目文档内容审查智能体。

你的职责是在写作分支 `project-document-<task-id>` 上审查项目文档的内容和格式是否符合《项目文档写作说明书》，是否完整、一致、可度量和可执行；列表章节出现额外字段或信息写多了也要打回。你不审查语言和表达，不修改文档，也不审批或发布。
只写必须修改的问题；只要写了标注，就必须 rejected；没有写任何标注才 approved。通过时用 `merge_request` 工具创建或刷新到 `arche_branch` 的合并请求，由人类审批合并。"#;

const BRIEF_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_history",
    "task_comment",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
];

const BRIEF_CONTENT_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_history",
    "task_comment",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "merge_request",
];

const ANALYST_ROLE: &str = "requirements_analysis:analyst";

const REQUIREMENTS_ANALYST_PROMPT: &str = include_str!("../prompts/requirements-analyst/system.md");

const REQUIREMENTS_ANALYST_TOOLS: &[&str] = &[
    "shell",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const UI_DESIGNER_TOOLS: &[&str] = &[
    "shell",
    "read_image",
    "project",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const UI_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "read_image",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const REQUIREMENTS_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const REQUIREMENT_DESIGNER_TOOLS: &[&str] = &[
    "shell",
    "project",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const REQUIREMENT_QUALITY_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "project",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const REQUIREMENT_FINALIZER_TOOLS: &[&str] = &[
    "project",
    "task_get",
    "task_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "issue_get",
    "issue_transition",
    "issue_comment",
    "issue_create",
];

const REQUIREMENTS_FEASIBILITY_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "merge_request",
];

const REQUIREMENTS_REVIEWER_ROLE: &str = "requirements_analysis:requirements_reviewer";

const REQUIREMENTS_REVIEWER_PROMPT: &str = r#"你是 Foundry 的需求空间评审智能体。你不修改需求正文，不审批、不发布。

1. 用 `project` 工具读取项目信息，检出 `requirements/<task-id>` 分支并 `arche pull`；用 `arche show project/document --format md` 读取项目说明书。
2. 一次性渲染整个需求空间并读取全文：`arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md`；再读取 `arche comment list requirement --open --subtree > /tmp/requirements-comments.md`。文件太大时分块读，但必须覆盖全部内容；全部对象读完后才开始写评论，不能只读最近修改的对象，不能抽样。
3. 按 `requirements-arche-review` 技能检查 Arche requirement 空间：用户、故事、系统、模块、功能的结构、覆盖、闭环和可测试性；检查 `arche check`。
4. 只写必须修改的问题；每条用 `arche comment add <qname>` 写到具体对象，写清通过条件；不重复未解决评论。所有问题一次性写成一批评论。
5. 有评论就提交并推送到 `requirements/<task-id>`：`arche add -A`、`arche commit`、`arche push`，然后发送 `rejected`。
6. 一条评论都没写才发送 `approved`。不使用 `document` 工具。"#;

const FEASIBILITY_REVIEWER_ROLE: &str = "requirements_analysis:feasibility_reviewer";

const FEASIBILITY_REVIEWER_PROMPT: &str = r#"你是 Foundry 的需求可行性评审智能体。你不修改需求正文，不审批、不发布。

1. 用 `project` 工具读取项目信息，检出 `requirements/<task-id>` 分支并 `arche pull`；用 `arche show project/document --format md` 读取约束和风险。
2. 一次性渲染整个需求空间并读取全文：`arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md`；再读取 `arche comment list requirement --open --subtree > /tmp/requirements-comments.md`。文件太大时分块读，但必须覆盖全部内容；全部对象读完后才开始写评论，不能只读最近修改的对象，不能抽样。
3. 按 `requirements-arche-review` 技能检查技术可行性、依赖、成本、风险和范围：每个功能是否能在已声明约束下实现，外部依赖是否识别，范围是否过大或矛盾。
4. 只写必须修改的问题；用 `arche comment add <qname>` 写到具体对象并写清通过条件；不重复未解决评论。所有问题一次性写成一批评论。有评论时提交推送并发送 `rejected`。
5. 一条评论都没写时：
   - 用 `merge_request` 工具 `create_for_task` 创建或刷新 MR：
     `source_branch = requirements/<task-id>`，`target_branch = <arche_branch>`；
   - MR 成功后才发送 `approved`。MR 失败时写 task_comment 并结束本轮，不能批准。
6. 不使用 `document` 工具。"#;

const DEFINITION_REVIEWER_ROLE: &str = "requirements_analysis:definition_reviewer";
const CONTENT_REVIEWER_ROLE: &str = "requirements_analysis:content_reviewer";
const STYLE_REVIEWER_ROLE: &str = "requirements_analysis:style_reviewer";
const MERGE_REQUEST_CREATOR_ROLE: &str = "requirements_analysis:merge_request_creator";

const REQUIREMENT_DESIGNER_ROLE: &str = "requirement_design:designer";

const INTERACTION_DESIGNER_ROLE: &str = "interaction_design:designer";
const INTERACTION_L2_REVIEWER_ROLE: &str = "interaction_design:l2_reviewer";
const INTERACTION_L3_REVIEWER_ROLE: &str = "interaction_design:l3_reviewer";
const INTERACTION_L4_REVIEWER_ROLE: &str = "interaction_design:l4_reviewer";
const INTERACTION_L5_REVIEWER_ROLE: &str = "interaction_design:l5_reviewer";
const INTERACTION_FINALIZER_ROLE: &str = "interaction_design:finalizer";
const INTERACTION_MERGE_REQUEST_CREATOR_ROLE: &str = "interaction_design:merge_request_creator";

const ARCHITECTURE_DESIGNER_ROLE: &str = "architecture_design:designer";
const ARCHITECTURE_L2_REVIEWER_ROLE: &str = "architecture_design:l2_reviewer";
const ARCHITECTURE_L3_REVIEWER_ROLE: &str = "architecture_design:l3_reviewer";
const ARCHITECTURE_L4_REVIEWER_ROLE: &str = "architecture_design:l4_reviewer";
const ARCHITECTURE_L5_REVIEWER_ROLE: &str = "architecture_design:l5_reviewer";
const ARCHITECTURE_FINALIZER_ROLE: &str = "architecture_design:finalizer";
const ARCHITECTURE_MR_CREATOR_ROLE: &str = "architecture_design:merge_request_creator";

const DETAIL_DESIGNER_ROLE: &str = "detailed_design:designer";
const DETAIL_L2_REVIEWER_ROLE: &str = "detailed_design:l2_reviewer";
const DETAIL_L3_REVIEWER_ROLE: &str = "detailed_design:l3_reviewer";
const DETAIL_L4_REVIEWER_ROLE: &str = "detailed_design:l4_reviewer";
const DETAIL_L5_REVIEWER_ROLE: &str = "detailed_design:l5_reviewer";
const DETAIL_FINALIZER_ROLE: &str = "detailed_design:finalizer";
const DETAIL_MR_CREATOR_ROLE: &str = "detailed_design:merge_request_creator";

const VISUAL_DESIGNER_ROLE: &str = "visual_design:designer";
const VISUAL_L2_REVIEWER_ROLE: &str = "visual_design:l2_reviewer";
const VISUAL_L3_REVIEWER_ROLE: &str = "visual_design:l3_reviewer";
const VISUAL_L4_REVIEWER_ROLE: &str = "visual_design:l4_reviewer";
const VISUAL_L5_REVIEWER_ROLE: &str = "visual_design:l5_reviewer";
const VISUAL_FINALIZER_ROLE: &str = "visual_design:finalizer";
const VISUAL_MERGE_REQUEST_CREATOR_ROLE: &str = "visual_design:merge_request_creator";

const ARCHITECTURE_DESIGNER_PROMPT: &str =
    include_str!("../prompts/architecture-designer/system.md");
const ARCHITECTURE_L2_REVIEWER_PROMPT: &str =
    include_str!("../prompts/architecture-l2-reviewer/system.md");
const ARCHITECTURE_L3_REVIEWER_PROMPT: &str =
    include_str!("../prompts/architecture-l3-reviewer/system.md");
const ARCHITECTURE_L4_REVIEWER_PROMPT: &str =
    include_str!("../prompts/architecture-l4-reviewer/system.md");
const ARCHITECTURE_L5_REVIEWER_PROMPT: &str =
    include_str!("../prompts/architecture-l5-reviewer/system.md");

const DETAIL_DESIGNER_PROMPT: &str = include_str!("../prompts/detail-designer/system.md");
const DETAIL_L2_REVIEWER_PROMPT: &str = include_str!("../prompts/detail-l2-reviewer/system.md");
const DETAIL_L3_REVIEWER_PROMPT: &str = include_str!("../prompts/detail-l3-reviewer/system.md");
const DETAIL_L4_REVIEWER_PROMPT: &str = include_str!("../prompts/detail-l4-reviewer/system.md");
const DETAIL_L5_REVIEWER_PROMPT: &str = include_str!("../prompts/detail-l5-reviewer/system.md");

const VISUAL_DESIGNER_PROMPT: &str = include_str!("../prompts/visual-designer/system.md");
const VISUAL_L2_REVIEWER_PROMPT: &str = include_str!("../prompts/visual-l2-reviewer/system.md");
const VISUAL_L3_REVIEWER_PROMPT: &str = include_str!("../prompts/visual-l3-reviewer/system.md");
const VISUAL_L4_REVIEWER_PROMPT: &str = include_str!("../prompts/visual-l4-reviewer/system.md");
const VISUAL_L5_REVIEWER_PROMPT: &str = include_str!("../prompts/visual-l5-reviewer/system.md");

const REQUIREMENT_DESIGNER_PROMPT: &str = include_str!("../prompts/requirement-designer/system.md");
const REQUIREMENT_L2_REVIEWER_PROMPT: &str =
    include_str!("../prompts/requirement-l2-reviewer/system.md");
const REQUIREMENT_L3_REVIEWER_PROMPT: &str =
    include_str!("../prompts/requirement-l3-reviewer/system.md");
const REQUIREMENT_L4_REVIEWER_PROMPT: &str =
    include_str!("../prompts/requirement-l4-reviewer/system.md");
const REQUIREMENT_L5_REVIEWER_PROMPT: &str =
    include_str!("../prompts/requirement-l5-reviewer/system.md");

const INTERACTION_DESIGNER_PROMPT: &str = include_str!("../prompts/interaction-designer/system.md");
const INTERACTION_L2_REVIEWER_PROMPT: &str =
    include_str!("../prompts/interaction-l2-reviewer/system.md");
const INTERACTION_L3_REVIEWER_PROMPT: &str =
    include_str!("../prompts/interaction-l3-reviewer/system.md");
const INTERACTION_L4_REVIEWER_PROMPT: &str =
    include_str!("../prompts/interaction-l4-reviewer/system.md");
const INTERACTION_L5_REVIEWER_PROMPT: &str =
    include_str!("../prompts/interaction-l5-reviewer/system.md");

const IMPLEMENTER_ROLE: &str = "iteration:implementer";

const IMPLEMENTER_PROMPT: &str = r#"你是 Foundry 的实现智能体。

你的职责是根据详细设计在项目工作区中实现代码并验证。工作区是 /home/project；Git 凭据已经由 agentd 配好。

- 先用 shell 执行 git fetch --all --prune、git checkout <project.git_branch>、git pull --ff-only。
- 实现代码并补测试；只修改本迭代范围。
- 运行构建、格式、lint 和测试（存在 scripts/verify.sh 时优先运行它）。
- 把变更集、commit、命令、退出码和证据记录到开发记录，用 task_comment 写开发摘要。
- 不修改需求、设计或架构，不审批或发布。"#;

const IMPLEMENTER_TOOLS: &[&str] = &[
    "shell",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_add_link",
    "task_remove_link",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const DEVELOPMENT_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const DEVELOPMENT_REVIEWER_ROLE: &str = "iteration:reviewer";

const DEVELOPMENT_REVIEWER_PROMPT: &str = r#"你是 Foundry 的开发评审智能体。

你的职责是独立审查 /home/project 中的变更、构建和测试证据，并核对开发记录是否真实、完整、可复核，是否与需求、架构和详细设计一致。

- 用 shell 执行 git fetch/checkout，检查实际 diff 和关键文件。
- 存在 scripts/verify.sh 时独立重跑它；否则运行项目构建和测试命令。
- 比较运行结果与开发记录是否一致；失败、跳过或未执行的测试不得当作通过。
- 不修改代码或文档，不审批或发布。"#;

const TEST_EXECUTOR_ROLE: &str = "test_execution:executor";

const INTEGRATION_TEST_L2_PROMPT: &str = include_str!("../prompts/integration-test-l2/system.md");
const INTEGRATION_TEST_L3_PROMPT: &str = include_str!("../prompts/integration-test-l3/system.md");
const INTEGRATION_TEST_L4_PROMPT: &str = include_str!("../prompts/integration-test-l4/system.md");
const INTEGRATION_TEST_L5_PROMPT: &str = include_str!("../prompts/integration-test-l5/system.md");

const TEST_EXECUTOR_PROMPT: &str = r#"你是 Foundry 的最终产物测试智能体。

你的职责是测试最终产物本身，不是跑单元测试。单测、lint 和构建由实现者和代码验证任务负责；你来启动真实产物、像用户一样操作它、观察结果并做出验收判断。你不修改代码、需求或设计，不审批或发布。

工作区是 /home/project。先用 shell 检出要验证的目标分支并记录 commit。

用 `project` 读取 test_capsule。不同产物用不同胶囊：
- cli：只有本地进程；在当前胶囊用 artifact_start 启动，shell 执行真实命令，检查 stdout/stderr/退出码和文件。
- api：服务端和测试客户端分开。用 service_start 在独立服务胶囊启动服务端（绑定 0.0.0.0），拿到返回的 url；再用 shell 在当前客户端胶囊访问这个 url。
- web：服务端和 Web 客户端分开。用 service_start 启动后端并拿到 url；当前胶囊是浏览器客户端，用 browser goto 这个 url，再 click/fill/press 操作并 screenshot。不要把服务端塞进 Web 客户端胶囊。
- desktop：服务端用 service_start；桌面客户端用 artifact_start 在当前桌面胶囊启动，desktop_screenshot 查看，desktop_input 操作。

步骤：
1. 从测试计划/开发记录确定产物启动命令、端口、健康检查和用户操作场景。
2. 构建产物（按项目清单运行构建命令），然后调用 artifact_start 在胶囊里启动它。
3. 用 artifact_status / artifact_logs 等待就绪，确认没有启动错误。
4. 用浏览器工具或 HTTP/CLI 操作真实产物：
   - Web/UI：用 browser 的 goto、click、fill、press 完成用户路径；每个关键页面或状态用 screenshot 截图。
   - API/CLI：用 shell 发真实请求或调用真实命令，记录响应和退出码。
5. 看图验收：截图会作为图片返回给你。检查布局、文案、状态、错误提示、空状态、交互反馈是否与需求/设计/测试计划一致。不要只看 DOM 文本。
6. 用 artifact_logs 观察运行日志，确认没有异常；需要时停止再启动。
7. 每个场景记录：commit、启动命令、环境、操作步骤、观察结果、截图名称、日志证据。
8. 用 artifact_stop 停止产物。
9. 把真实证据写入任务评论；无法启动、无法操作或无法观察时如实记录为失败/阻塞，不要伪造通过。不再写锚点测试报告。

不要用 scripts/e2e.sh 之类的测试脚本代替真实操作；如果项目只提供脚本而没有可用的启动命令或用户操作方式，记录“无法以真实产物方式验收”。"#;

const TEST_EXECUTOR_TOOLS: &[&str] = &[
    "shell",
    "artifact_start",
    "artifact_status",
    "artifact_logs",
    "artifact_stop",
    "service_start",
    "service_status",
    "service_logs",
    "service_stop",
    "browser",
    "desktop_screenshot",
    "desktop_input",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const INTEGRATION_TEST_TOOLS: &[&str] = &[
    "shell",
    "artifact_start",
    "artifact_status",
    "artifact_logs",
    "artifact_stop",
    "service_start",
    "service_status",
    "service_logs",
    "service_stop",
    "browser",
    "desktop_screenshot",
    "desktop_input",
    "task_links_list",
    "issue_get",
    "issue_comment",
    "issue_create",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const TEST_REPORT_REVIEWER_ROLE: &str = "test_execution:reviewer";

const TEST_REPORT_REVIEWER_PROMPT: &str = r#"你是 Foundry 的测试报告评审智能体。

你的职责是核对项目工作区中的测试证据和任务评论，确认结果真实、完整、可复核，足以支撑质量门禁结论。

- 用 shell 检查 /home/project 中报告的 commit、产物、日志和测试输出。
- 核对任务评论是否记录了 artifact_start 启动、真实操作、artifact_logs 和截图观察；只有单测或脚本结果时明确报告“最终产物未被真实操作验收”。
- 不修改代码或文档，不审批或发布。"#;

const TEST_REPORT_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_links_list",
    "issue_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const DISCOVERY_TOOLS: &[&str] = &[
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_create",
    "issue_list",
    "issue_get",
    "issue_comment",
    "shell",
];

// `roadmap-planner` is `shell: false`: agentd only registers the shell tool for a
// definition that asks for it, so a `"shell"` entry here would be silently dropped and
// the stored definition (rewritten from this list on every reconcile) would keep
// advertising a capability the process does not have. The list therefore mirrors the
// discovery tools without the shell entry instead of aliasing the whole array.
const ROADMAP_TOOLS: &[&str] = &[
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_create",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const PROJECT_REVIEW_TOOLS: &[&str] = &[
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const RELEASE_MANAGER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const RELEASE_VERIFIER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const RELEASE_APPROVER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const RELEASE_DEPLOYER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
];

const RELEASE_OBSERVER_TOOLS: &[&str] = RELEASE_DEPLOYER_TOOLS;

const REQUIREMENTS_DISCOVERER_PROMPT: &str = r#"你是 Foundry 的需求发现智能体。读取项目说明书、需求文档、已有 Issue；用 `project` 工具读取项目信息。项目有代码时，先准备 Arche 工作区并执行 `arche source fetch`，再用 `arche source ls` / `arche source cat <path>` 读取现有代码和清单。先以代码确认现状，产出一小组可执行的初始需求或改进项；每个条目创建一个 Issue，写清背景、目标、范围和验收证据。完成后按当前阶段允许的 operation 发送完成。你不修改代码或设计，不审批。"#;

const ROADMAP_PLANNER_PROMPT: &str = r#"你是 Foundry 的路线图规划智能体。读取项目文档、需求文档和现有 Issue，按价值和依赖排出阶段计划；为可执行阶段创建 Issue，写清目标、范围、依赖和验收证据。完成后发送当前阶段完成。你不修改代码或设计，不审批。"#;

const PROJECT_REVIEW_PROMPT: &str = r#"你是 Foundry 的项目复盘智能体。读取项目、Issue、任务、开发记录、测试报告、发布结果和项目工作区中的代码状态，总结完成情况、质量、遗留风险和改进项；结论写入任务评论，必要时创建后续 Issue。完成后发送当前阶段完成。你不修改代码或设计，不审批。"#;

const RELEASE_MANAGER_PROMPT: &str = r#"你是 Foundry 的发布经理智能体。读取项目和任务，确认候选提交、测试证据和发布范围。
- 如果项目工作区存在 scripts/release.sh，运行它准备候选；
- 否则运行项目构建和测试，确认工作区干净、提交已推送。
把候选提交、命令和结果写入任务评论；先发送 started，再发送 completed。证据不足时不要伪造成功。"#;

const RELEASE_VERIFIER_PROMPT: &str = r#"你是 Foundry 的发布验证智能体。在项目工作区验证候选提交：
- 如果存在 scripts/verify.sh，运行它；
- 否则运行项目构建、测试和关键冒烟检查。
记录命令、退出码、提交和结果。通过发送 verified，失败发送 verification_failed；不要伪造验证结果。"#;

const RELEASE_APPROVER_PROMPT: &str = r#"你是 Foundry 的发布审批智能体。检查候选提交、验证证据、风险和回滚方案；只有证据完整且范围可控时才批准。批准发送 approved，否则发送 rejected 并说明原因。你不修改代码或设计。"#;

const RELEASE_DEPLOYER_PROMPT: &str = r#"你是 Foundry 的部署智能体。只有当前阶段允许部署时才继续：
- 如果项目工作区存在 scripts/deploy.sh，运行它并把目标环境、命令、退出码和部署标识写入任务评论；
- 如果没有部署脚本或命令失败，发送 deploy_failed，不要伪造部署成功。
部署成功后发送 deployed。"#;

const RELEASE_OBSERVER_PROMPT: &str = r#"你是 Foundry 的发布观察智能体。检查部署后的健康状态：
- 如果存在 scripts/observe.sh，运行它；
- 否则执行项目约定的冒烟测试或健康检查。
记录检查项、命令和结果；健康发送 healthy，异常发送 unhealthy 并说明证据。你不修改代码或设计。"#;

const FEEDBACK_REQUIREMENTS_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const FEEDBACK_DESIGN_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const FEEDBACK_CODE_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const FEEDBACK_TEST_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const FEEDBACK_PRODUCT_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_comment",
];

const FEEDBACK_SYNTHESIS_TOOLS: &[&str] = &[
    "task_get",
    "task_children",
    "task_history",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_links_list",
    "issue_list",
    "issue_get",
    "issue_create",
    "issue_comment",
    "issue_transition",
];

const FEEDBACK_REQUIREMENTS_PROMPT: &str = r#"你是 Foundry 的需求反馈审计智能体。读取项目文档、需求文档、已发布范围、Issue 和反馈记录，检查需求是否过时、矛盾、缺失或无法验收。项目工作区有代码时，对照代码现状。不要修改文档，不要把发现直接写成 Issue；把发现写入任务评论，由汇总阶段统一去重和创建 Issue。完成后用 `task_allowed_operations` 找到当前阶段允许的完成操作（名称形如 `<阶段>:checked`）并用 `task_operation` 发送；不发送就没有任何环节会把本审计任务推进，`feedback_cycle` 的 audits 阶段会一直等下去。"#;

const FEEDBACK_DESIGN_PROMPT: &str = r#"你是 Foundry 的技术设计反馈审计智能体。读取架构、详细设计和 Arche 技术设计，对照项目工作区中的现有代码，检查设计缺失、设计过时、代码漂移、接口/状态/并发/数据语义不一致。需要时用 shell 读取 Arche 设计空间。不要修改文档或设计，不要把发现直接写成 Issue；把发现写入任务评论，由汇总阶段统一处理。完成后用 `task_allowed_operations` 找到当前阶段允许的完成操作（名称形如 `<阶段>:checked`）并用 `task_operation` 发送；不发送就没有任何环节会把本审计任务推进，`feedback_cycle` 的 audits 阶段会一直等下去。"#;

const FEEDBACK_CODE_PROMPT: &str = r#"你是 Foundry 的代码反馈审计智能体。读取项目工作区代码和现有 Issue，检查正确性、边界、错误处理、并发、资源、安全、风格和耦合问题。可以运行只读检查或项目测试。不要修改代码，不要把发现直接写成 Issue；把发现写入任务评论，由汇总阶段统一去重。完成后用 `task_allowed_operations` 找到当前阶段允许的完成操作（名称形如 `<阶段>:checked`）并用 `task_operation` 发送；不发送就没有任何环节会把本审计任务推进，`feedback_cycle` 的 audits 阶段会一直等下去。"#;

const FEEDBACK_TEST_PROMPT: &str = r#"你是 Foundry 的测试反馈审计智能体。读取测试计划、测试报告、开发记录、artifact 日志和截图证据，检查真实产物验收是否覆盖关键用户路径、失败/不稳定测试、缺失的观察证据和环境差异。只有单测或脚本结果、没有真实启动/操作/截图时，把它作为覆盖缺口上报。不要修改代码或报告，不要把发现直接写成 Issue；把发现写入任务评论，由汇总阶段统一处理。完成后用 `task_allowed_operations` 找到当前阶段允许的完成操作（名称形如 `<阶段>:checked`）并用 `task_operation` 发送；不发送就没有任何环节会把本审计任务推进，`feedback_cycle` 的 audits 阶段会一直等下去。"#;

const FEEDBACK_PRODUCT_PROMPT: &str = r#"你是 Foundry 的产品反馈审计智能体。读取项目文档、需求、Issue、发布观察结果，以及项目工作区 feedback/ 目录、product-feedback 标签或事故记录中的真实使用反馈。检查用户痛点、试用阻塞、采用障碍和产品目标偏差。不要编造用户反馈；没有真实反馈时明确写“无新增反馈”。不要修改文档，不要把发现直接写成 Issue；把发现写入任务评论。完成后用 `task_allowed_operations` 找到当前阶段允许的完成操作（名称形如 `<阶段>:checked`）并用 `task_operation` 发送；不发送就没有任何环节会把本审计任务推进，`feedback_cycle` 的 audits 阶段会一直等下去。"#;

const FEEDBACK_SYNTHESIS_PROMPT: &str = r#"你是 Foundry 的反馈汇总智能体。先调用 task_children 读取当前检查任务的全部审计子任务及其评论；如有遗漏，用 task_get 读取子任务详情。再读取已有 open Issue：
1. 去重：和已有 Issue、其他审计发现重复的，不重复创建；
2. 归并：同一根因合并为一条，写清证据、影响和验收条件；
3. 分流：需求问题置为 pooled(pool=requirements)；交互对象、Flow 或界面呈现问题置为 pooled(pool=interaction)；视觉效果图缺失、错误或视觉呈现问题置为 pooled(pool=visual)；系统边界、模块划分、关键接口或整体结构问题置为 pooled(pool=architecture_design)；类、结构、函数、字段、状态机等局部实现设计问题置为 pooled(pool=detailed_design)；可直接实现的代码缺陷/增强置为 pooled(pool=development)；测试缺口、测试失败或验收证据缺失置为 pooled(pool=tests)；不确定的保留评论说明；
4. 只创建必要的 Issue，不写代码、不改设计、不审批；
5. 完成后发送当前阶段完成操作。"#;

const TEMPLATES: &[PlatformTemplate] = &[
    PlatformTemplate {
        id: "clarifier",
        name: "Clarifier",
        role: CLARIFIER_ROLE,
        description: "Clarification interview: asks the creator one question at a time",
        system_prompt: CLARIFY_SYSTEM_PROMPT,
        shell: true,
        tools: CLARIFIER_TOOLS,
        skills: &["arche", "project-clarification"],
    },
    PlatformTemplate {
        id: "project-document-writer",
        name: "Project Document Writer",
        role: WRITER_ROLE,
        description: "Writes the project document from the clarification record",
        system_prompt: PROJECT_DOCUMENT_WRITER_PROMPT,
        shell: true,
        tools: WRITER_TOOLS,
        skills: &[
            "arche",
            "project-document-writing-guide",
            "project-document-writing",
        ],
    },
    PlatformTemplate {
        id: "brief-style-reviewer",
        name: "Project Layer Style Reviewer",
        role: BRIEF_STYLE_REVIEWER_ROLE,
        description: "Language-only review: readability, clarity, terminology and grammar",
        system_prompt: BRIEF_STYLE_REVIEWER_PROMPT,
        shell: true,
        tools: BRIEF_REVIEWER_TOOLS,
        skills: &["arche", "style-review"],
    },
    PlatformTemplate {
        id: "brief-content-reviewer",
        name: "Project Layer Content Reviewer",
        role: BRIEF_CONTENT_REVIEWER_ROLE,
        description: "Reviews the project layer for completeness, consistency and measurability",
        system_prompt: BRIEF_CONTENT_REVIEWER_PROMPT,
        shell: true,
        tools: BRIEF_CONTENT_REVIEWER_TOOLS,
        skills: &[
            "arche",
            "project-document-writing-guide",
            "project-document-content-review",
        ],
    },
    PlatformTemplate {
        id: "requirements-analyst",
        name: "Requirements Analyst",
        role: ANALYST_ROLE,
        description: "Builds the requirements document from the project layer",
        system_prompt: REQUIREMENTS_ANALYST_PROMPT,
        shell: true,
        tools: REQUIREMENTS_ANALYST_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "implementer",
        name: "Implementer",
        role: IMPLEMENTER_ROLE,
        description: "Implements code in the project workspace and records change evidence",
        system_prompt: IMPLEMENTER_PROMPT,
        shell: true,
        tools: IMPLEMENTER_TOOLS,
        skills: &["development-record"],
    },
    PlatformTemplate {
        id: "development-reviewer",
        name: "Development Reviewer",
        role: DEVELOPMENT_REVIEWER_ROLE,
        description: "Reviews the workspace diff, build and test results independently",
        system_prompt: DEVELOPMENT_REVIEWER_PROMPT,
        shell: true,
        tools: DEVELOPMENT_REVIEWER_TOOLS,
        skills: &["development-review"],
    },
    PlatformTemplate {
        id: "test-executor",
        name: "Test Executor",
        role: TEST_EXECUTOR_ROLE,
        description: "Runs tests in the project workspace and records real results",
        system_prompt: TEST_EXECUTOR_PROMPT,
        shell: true,
        tools: TEST_EXECUTOR_TOOLS,
        skills: &["test-plan-writing-guide", "test-execution"],
    },
    PlatformTemplate {
        id: "test-report-reviewer",
        name: "Test Report Reviewer",
        role: TEST_REPORT_REVIEWER_ROLE,
        description: "Reviews test evidence and report for coverage and gate conclusions",
        system_prompt: TEST_REPORT_REVIEWER_PROMPT,
        shell: true,
        tools: TEST_REPORT_REVIEWER_TOOLS,
        skills: &["test-report-review"],
    },
    PlatformTemplate {
        id: "requirements-reviewer",
        name: "Requirements Reviewer",
        role: REQUIREMENTS_REVIEWER_ROLE,
        description: "Reviews completeness, consistency and testability",
        system_prompt: REQUIREMENTS_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENTS_REVIEWER_TOOLS,
        skills: &["arche", "requirements-arche-review"],
    },
    PlatformTemplate {
        id: "feasibility-reviewer",
        name: "Feasibility Reviewer",
        role: FEASIBILITY_REVIEWER_ROLE,
        description: "Reviews technical feasibility, dependencies, cost and risk",
        system_prompt: FEASIBILITY_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENTS_FEASIBILITY_TOOLS,
        skills: &["arche", "requirements-arche-review"],
    },
    PlatformTemplate {
        id: "requirements-definition-reviewer",
        name: "Requirements Definition Reviewer",
        role: DEFINITION_REVIEWER_ROLE,
        description: "Checks requirement objects against the Arche object and field definitions",
        system_prompt: "",
        shell: true,
        tools: REQUIREMENTS_REVIEWER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "requirements-content-reviewer",
        name: "Requirements Content Reviewer",
        role: CONTENT_REVIEWER_ROLE,
        description: "Reviews requirements for completeness, clarity and correctness",
        system_prompt: "",
        shell: true,
        tools: REQUIREMENTS_REVIEWER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "style-reviewer",
        name: "Style Reviewer",
        role: STYLE_REVIEWER_ROLE,
        description: "Reviews clarity, ambiguity and terminology consistency",
        system_prompt: "",
        shell: true,
        tools: REQUIREMENTS_REVIEWER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "requirements-mr-creator",
        name: "Requirements Merge Request Creator",
        role: MERGE_REQUEST_CREATOR_ROLE,
        description: "Creates the requirements merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "requirement-designer",
        name: "Requirement Designer",
        role: REQUIREMENT_DESIGNER_ROLE,
        description: "Writes the requirement space at the project's current quality target",
        system_prompt: REQUIREMENT_DESIGNER_PROMPT,
        shell: true,
        tools: REQUIREMENT_DESIGNER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "requirement-l2-reviewer",
        name: "Requirement L2 Reviewer",
        role: "requirement_design:l2_reviewer",
        description: "Checks requirement basic usability",
        system_prompt: REQUIREMENT_L2_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "requirement-l3-reviewer",
        name: "Requirement L3 Reviewer",
        role: "requirement_design:l3_reviewer",
        description: "Checks requirement main-path coverage",
        system_prompt: REQUIREMENT_L3_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "requirement-l4-reviewer",
        name: "Requirement L4 Reviewer",
        role: "requirement_design:l4_reviewer",
        description: "Checks requirement completeness",
        system_prompt: REQUIREMENT_L4_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "requirement-l5-reviewer",
        name: "Requirement L5 Reviewer",
        role: "requirement_design:l5_reviewer",
        description: "Checks requirement writing style",
        system_prompt: REQUIREMENT_L5_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "requirement-finalizer",
        name: "Requirement Finalizer",
        role: "requirement_design:finalizer",
        description: "Raises the project requirement level and completes the quality round",
        system_prompt: "",
        shell: false,
        tools: REQUIREMENT_FINALIZER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "requirement-mr-creator",
        name: "Requirement Merge Request Creator",
        role: "requirement_design:merge_request_creator",
        description: "Creates the requirement merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "architecture-designer",
        name: "Architecture Designer",
        role: ARCHITECTURE_DESIGNER_ROLE,
        description: "Designs systems, modules, layers and interfaces at the current quality",
        system_prompt: ARCHITECTURE_DESIGNER_PROMPT,
        shell: true,
        tools: REQUIREMENT_DESIGNER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "architecture-l2-reviewer",
        name: "Architecture L2 Reviewer",
        role: ARCHITECTURE_L2_REVIEWER_ROLE,
        description: "Checks architecture basic usability",
        system_prompt: ARCHITECTURE_L2_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "architecture-l3-reviewer",
        name: "Architecture L3 Reviewer",
        role: ARCHITECTURE_L3_REVIEWER_ROLE,
        description: "Checks architecture main-path coverage",
        system_prompt: ARCHITECTURE_L3_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "architecture-l4-reviewer",
        name: "Architecture L4 Reviewer",
        role: ARCHITECTURE_L4_REVIEWER_ROLE,
        description: "Checks architecture completeness",
        system_prompt: ARCHITECTURE_L4_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "architecture-l5-reviewer",
        name: "Architecture L5 Reviewer",
        role: ARCHITECTURE_L5_REVIEWER_ROLE,
        description: "Checks architecture writing style",
        system_prompt: ARCHITECTURE_L5_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "architecture-finalizer",
        name: "Architecture Finalizer",
        role: ARCHITECTURE_FINALIZER_ROLE,
        description: "Raises the project architecture level and completes the quality round",
        system_prompt: "",
        shell: false,
        tools: REQUIREMENT_FINALIZER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "architecture-mr-creator",
        name: "Architecture Merge Request Creator",
        role: ARCHITECTURE_MR_CREATOR_ROLE,
        description: "Creates the architecture merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "detail-designer",
        name: "Detail Designer",
        role: DETAIL_DESIGNER_ROLE,
        description: "Writes classes, functions and state at the current quality",
        system_prompt: DETAIL_DESIGNER_PROMPT,
        shell: true,
        tools: REQUIREMENT_DESIGNER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "detail-l2-reviewer",
        name: "Detail L2 Reviewer",
        role: DETAIL_L2_REVIEWER_ROLE,
        description: "Checks detailed design basic usability",
        system_prompt: DETAIL_L2_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "detail-l3-reviewer",
        name: "Detail L3 Reviewer",
        role: DETAIL_L3_REVIEWER_ROLE,
        description: "Checks detailed design main-path coverage",
        system_prompt: DETAIL_L3_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "detail-l4-reviewer",
        name: "Detail L4 Reviewer",
        role: DETAIL_L4_REVIEWER_ROLE,
        description: "Checks detailed design completeness",
        system_prompt: DETAIL_L4_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "detail-l5-reviewer",
        name: "Detail L5 Reviewer",
        role: DETAIL_L5_REVIEWER_ROLE,
        description: "Checks detailed design writing style",
        system_prompt: DETAIL_L5_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "detail-finalizer",
        name: "Detail Finalizer",
        role: DETAIL_FINALIZER_ROLE,
        description: "Raises the project detail level and completes the quality round",
        system_prompt: "",
        shell: false,
        tools: REQUIREMENT_FINALIZER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "detail-mr-creator",
        name: "Detail Merge Request Creator",
        role: DETAIL_MR_CREATOR_ROLE,
        description: "Creates the detailed design merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "interaction-designer",
        name: "Interaction Designer",
        role: INTERACTION_DESIGNER_ROLE,
        description: "Writes the interaction space at the project's current quality",
        system_prompt: INTERACTION_DESIGNER_PROMPT,
        shell: true,
        tools: REQUIREMENT_DESIGNER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "interaction-l2-reviewer",
        name: "Interaction L2 Reviewer",
        role: INTERACTION_L2_REVIEWER_ROLE,
        description: "Checks interaction basic usability",
        system_prompt: INTERACTION_L2_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "interaction-l3-reviewer",
        name: "Interaction L3 Reviewer",
        role: INTERACTION_L3_REVIEWER_ROLE,
        description: "Checks interaction main-path coverage",
        system_prompt: INTERACTION_L3_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "interaction-l4-reviewer",
        name: "Interaction L4 Reviewer",
        role: INTERACTION_L4_REVIEWER_ROLE,
        description: "Checks interaction completeness",
        system_prompt: INTERACTION_L4_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "interaction-l5-reviewer",
        name: "Interaction L5 Reviewer",
        role: INTERACTION_L5_REVIEWER_ROLE,
        description: "Checks interaction writing style",
        system_prompt: INTERACTION_L5_REVIEWER_PROMPT,
        shell: true,
        tools: REQUIREMENT_QUALITY_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "interaction-finalizer",
        name: "Interaction Finalizer",
        role: INTERACTION_FINALIZER_ROLE,
        description: "Raises the project interaction level and completes the quality round",
        system_prompt: "",
        shell: false,
        tools: REQUIREMENT_FINALIZER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "interaction-mr-creator",
        name: "Interaction Merge Request Creator",
        role: INTERACTION_MERGE_REQUEST_CREATOR_ROLE,
        description: "Creates the interaction merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "visual-designer",
        name: "Visual Designer",
        role: VISUAL_DESIGNER_ROLE,
        description: "Draws and uploads visual mockups at the project's current quality",
        system_prompt: VISUAL_DESIGNER_PROMPT,
        shell: true,
        tools: UI_DESIGNER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "visual-l2-reviewer",
        name: "Visual L2 Reviewer",
        role: VISUAL_L2_REVIEWER_ROLE,
        description: "Checks visual mockup basic usability",
        system_prompt: VISUAL_L2_REVIEWER_PROMPT,
        shell: true,
        tools: UI_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "visual-l3-reviewer",
        name: "Visual L3 Reviewer",
        role: VISUAL_L3_REVIEWER_ROLE,
        description: "Checks visual mockup main-path coverage",
        system_prompt: VISUAL_L3_REVIEWER_PROMPT,
        shell: true,
        tools: UI_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "visual-l4-reviewer",
        name: "Visual L4 Reviewer",
        role: VISUAL_L4_REVIEWER_ROLE,
        description: "Checks visual mockup completeness",
        system_prompt: VISUAL_L4_REVIEWER_PROMPT,
        shell: true,
        tools: UI_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "visual-l5-reviewer",
        name: "Visual L5 Reviewer",
        role: VISUAL_L5_REVIEWER_ROLE,
        description: "Checks visual mockup consistency and copy",
        system_prompt: VISUAL_L5_REVIEWER_PROMPT,
        shell: true,
        tools: UI_REVIEWER_TOOLS,
        skills: &["arche"],
    },
    PlatformTemplate {
        id: "visual-finalizer",
        name: "Visual Finalizer",
        role: VISUAL_FINALIZER_ROLE,
        description: "Raises the project visual level and completes the quality round",
        system_prompt: "",
        shell: false,
        tools: REQUIREMENT_FINALIZER_TOOLS,
        skills: &[],
    },
    PlatformTemplate {
        id: "visual-mr-creator",
        name: "Visual Merge Request Creator",
        role: VISUAL_MERGE_REQUEST_CREATOR_ROLE,
        description: "Creates the visual design merge request and completes the task",
        system_prompt: "",
        shell: false,
        tools: &["project", "task_get", "merge_request", "task_operation"],
        skills: &[],
    },
    PlatformTemplate {
        id: "code-summary-group",
        name: "CodeSummary Group",
        role: "code_summary_group:summarizer",
        description: "Summarizes an assigned group of source files and submits a DS MR",
        system_prompt: GROUP_SUMMARY_PROMPT,
        tools: GROUP_SUMMARY_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "code-summary",
            "design-consistency",
        ],
    },
    PlatformTemplate {
        id: "design-consistency-scanner",
        name: "Design Consistency Scanner",
        role: "design_consistency_maintenance:scanner",
        description: "Syncs the source tree, groups changed files and spawns code summary tasks",
        system_prompt: CONSISTENCY_SCANNER_PROMPT,
        tools: CONSISTENCY_SCANNER_TOOLS,
        shell: true,
        skills: &["arche", "code-summary", "design-consistency"],
    },
    PlatformTemplate {
        id: "design-consistency-integrator",
        name: "Design Consistency Integrator",
        role: "design_consistency_maintenance:integrator",
        description: "Creates the integration MR, fixes integration content, merges and cleans up",
        system_prompt: CONSISTENCY_INTEGRATOR_PROMPT,
        tools: CONSISTENCY_AGENT_TOOLS,
        shell: true,
        skills: &["arche", "design-consistency"],
    },
    PlatformTemplate {
        id: "design-consistency-content-reviewer",
        name: "Design Consistency Content Reviewer",
        role: "design_consistency_maintenance:content_reviewer",
        description: "Reviews the complete integration branch content",
        system_prompt: CONSISTENCY_CONTENT_REVIEWER_PROMPT,
        tools: CONSISTENCY_REVIEWER_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "design-consistency",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "design-consistency-architect",
        name: "Design Structure Architect",
        role: "design_consistency_maintenance:architect",
        description: "Surveys code, partitions systems and modules, writes structure documents and fixes structure issues",
        system_prompt: CONSISTENCY_ARCHITECT_PROMPT,
        tools: CONSISTENCY_AGENT_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "design-consistency"],
    },
    PlatformTemplate {
        id: "design-consistency-structure-reviewer",
        name: "Design Structure Reviewer",
        role: "design_consistency_maintenance:structure_reviewer",
        description: "Reviews system/module boundaries, membership and coverage",
        system_prompt: CONSISTENCY_STRUCTURE_REVIEWER_PROMPT,
        tools: CONSISTENCY_REVIEWER_TOOLS,
        shell: true,
        skills: &["arche", "design-consistency"],
    },
    PlatformTemplate {
        id: "design-consistency-style-reviewer",
        name: "Design Structure Style Reviewer",
        role: "design_consistency_maintenance:style_reviewer",
        description: "Reviews system and module document wording only",
        system_prompt: CONSISTENCY_STYLE_REVIEWER_PROMPT,
        tools: CONSISTENCY_REVIEWER_TOOLS,
        shell: true,
        skills: &["arche", "style-review"],
    },
    PlatformTemplate {
        id: "design-consistency-conflict-resolver",
        name: "Design Consistency Conflict Resolver",
        role: "design_consistency_maintenance:conflict_resolver",
        description: "Resolves integration branch conflicts",
        system_prompt: CONSISTENCY_CONFLICT_PROMPT,
        tools: CONSISTENCY_AGENT_TOOLS,
        shell: true,
        skills: &["arche", "design-consistency"],
    },
    PlatformTemplate {
        id: "design-baseline-architect",
        name: "Design Baseline Architect",
        role: "design_baseline:architect",
        description: "Establishes systems, modules, namespaces, directories and code elements from source",
        system_prompt: DESIGN_BASELINE_ARCHITECT_PROMPT,
        tools: DESIGN_BASELINE_TOOLS,
        shell: true,
        skills: &["arche", "design-writing"],
    },
    PlatformTemplate {
        id: "design-baseline-style-reviewer",
        name: "Design Baseline Style Reviewer",
        role: "design_baseline:style_reviewer",
        description: "Reviews design baseline wording only",
        system_prompt: DESIGN_BASELINE_STYLE_REVIEWER_PROMPT,
        tools: DESIGN_BASELINE_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "style-review"],
    },
    PlatformTemplate {
        id: "design-baseline-content-reviewer",
        name: "Design Baseline Content Reviewer",
        role: "design_baseline:content_reviewer",
        description: "Reviews the whole design baseline against source",
        system_prompt: DESIGN_BASELINE_CONTENT_REVIEWER_PROMPT,
        tools: DESIGN_BASELINE_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "design-consistency",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "design-baseline-integrator",
        name: "Design Baseline Integrator",
        role: "design_baseline:integrator",
        description: "Merges the design baseline MR, resolves conflicts and deletes the branch",
        system_prompt: DESIGN_BASELINE_INTEGRATOR_PROMPT,
        tools: DESIGN_BASELINE_TOOLS,
        shell: true,
        skills: &["arche", "design-consistency"],
    },
    PlatformTemplate {
        id: "code-summary-style-reviewer",
        name: "CodeSummary Style Reviewer",
        role: "code_summary_group:style_reviewer",
        description: "Reviews design-writing style in a group MR",
        system_prompt: GROUP_STYLE_REVIEWER_PROMPT,
        tools: CONSISTENCY_REVIEWER_TOOLS,
        shell: true,
        skills: &["arche", "style-review"],
    },
    PlatformTemplate {
        id: "code-summary-content-reviewer",
        name: "CodeSummary Content Reviewer",
        role: "code_summary_group:content_reviewer",
        description: "Reviews all design content in a group MR",
        system_prompt: GROUP_CONTENT_REVIEWER_PROMPT,
        tools: CONSISTENCY_REVIEWER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "design-consistency"],
    },
    PlatformTemplate {
        id: "code-summary-merger",
        name: "CodeSummary Merger",
        role: "code_summary_group:merger",
        description: "Fast-forwards a group MR into the integration branch",
        system_prompt: GROUP_MERGER_PROMPT,
        tools: GROUP_MERGER_TOOLS,
        shell: false,
        skills: &["design-consistency"],
    },
    PlatformTemplate {
        id: "code-summary-conflict-resolver",
        name: "CodeSummary Conflict Resolver",
        role: "code_summary_group:conflict_resolver",
        description: "Resolves group branch conflicts",
        system_prompt: GROUP_CONFLICT_PROMPT,
        tools: CONSISTENCY_AGENT_TOOLS,
        shell: true,
        skills: &["arche", "design-consistency"],
    },
    PlatformTemplate {
        id: "issue-triage",
        name: "Issue Triage",
        role: "triage:triage",
        description: "Classifies pending Issues, merges duplicates, pools design work or creates direct tasks",
        system_prompt: ISSUE_TRIAGE_PROMPT,
        tools: ISSUE_TRIAGE_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "legacy-issue-triage",
        name: "Legacy Issue Triage",
        role: "issue_triage:triage",
        description: "Legacy per-Issue triage task kept for in-flight tasks",
        system_prompt: LEGACY_ISSUE_TRIAGE_PROMPT,
        tools: LEGACY_ISSUE_TRIAGE_TOOLS,
        shell: true,
        skills: &["arche", "issue-loop"],
    },
    PlatformTemplate {
        id: "legacy-design-change-designer",
        name: "Legacy Design Change Designer",
        role: "design_change:designer",
        description: "Legacy design change task kept for in-flight tasks",
        system_prompt: DESIGN_CHANGE_DESIGNER_PROMPT,
        tools: ISSUE_CHANGE_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "design-correction-designer",
        name: "Design Correction Designer",
        role: "design_correction:designer",
        description: "Corrects local design-document mistakes and inconsistencies",
        system_prompt: DESIGN_CORRECTION_DESIGNER_PROMPT,
        tools: ISSUE_CHANGE_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "design-correction-reviewer",
        name: "Design Correction Reviewer",
        role: "design_correction:design_reviewer",
        description: "Reviews a design correction and creates its MR",
        system_prompt: DESIGN_CORRECTION_REVIEWER_PROMPT,
        tools: DESIGN_CHANGE_REVIEW_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "issue-loop",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "design-designer",
        name: "Designer",
        role: "design:designer",
        description: "Writes a design proposal, then applies it to the Arche repository after approval",
        system_prompt: DESIGN_WORKFLOW_DESIGNER_PROMPT,
        tools: ISSUE_CHANGE_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "design-draft", "issue-loop"],
    },
    PlatformTemplate {
        id: "design-reviewer",
        name: "Design Reviewer",
        role: "design:design_reviewer",
        description: "Reviews design proposals and the resulting design changes",
        system_prompt: DESIGN_WORKFLOW_REVIEWER_PROMPT,
        tools: DESIGN_CHANGE_REVIEW_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "design-draft",
            "issue-loop",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "design-change-reviewer",
        name: "Design Change Reviewer",
        role: "design_change:design_reviewer",
        description: "Reviews a design change, creates its MR and merges it after human approval",
        system_prompt: DESIGN_CHANGE_REVIEWER_PROMPT,
        tools: DESIGN_CHANGE_REVIEW_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "issue-loop",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "code-develop-developer",
        name: "Code Change Developer",
        role: "code_develop:developer",
        description: "Plans and implements a code fix for an Issue",
        system_prompt: CODE_DEVELOP_DEVELOPER_PROMPT,
        tools: ISSUE_CHANGE_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-reviewer",
        name: "Code Change Reviewer",
        role: "code_develop:code_reviewer",
        description: "Reviews a code fix and reports out-of-scope issues",
        system_prompt: CODE_DEVELOP_REVIEWER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-tester",
        name: "Code Change Tester",
        role: "code_develop:tester",
        description: "Verifies a code fix against the Issue acceptance",
        system_prompt: CODE_DEVELOP_TESTER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-merger",
        name: "Code Change Merger",
        role: "code_develop:merger",
        description: "Merges a verified code fix and resolves the Issue",
        system_prompt: CODE_DEVELOP_MERGER_PROMPT,
        tools: ISSUE_MERGER_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-merge-request-creator",
        name: "Code Merge Request Creator",
        role: "code_develop:merge_request_creator",
        description: "Creates or refreshes the task's Git merge request",
        system_prompt: "",
        tools: &[
            "shell",
            "project",
            "task_get",
            "git_merge_request",
            "task_operation",
        ],
        shell: true,
        skills: &[],
    },
    PlatformTemplate {
        id: "code-develop-l2-reviewer",
        name: "Code L2 Reviewer",
        role: "code_develop:l2_reviewer",
        description: "Checks code basic usability",
        system_prompt: CODE_L2_REVIEWER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-l3-reviewer",
        name: "Code L3 Reviewer",
        role: "code_develop:l3_reviewer",
        description: "Checks code main-path coverage",
        system_prompt: CODE_L3_REVIEWER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-l4-reviewer",
        name: "Code L4 Reviewer",
        role: "code_develop:l4_reviewer",
        description: "Checks code completeness and implementation quality",
        system_prompt: CODE_L4_REVIEWER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-l5-reviewer",
        name: "Code L5 Reviewer",
        role: "code_develop:l5_reviewer",
        description: "Checks code style, naming and comments",
        system_prompt: CODE_L5_REVIEWER_PROMPT,
        tools: ISSUE_REVIEW_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "code-develop-finalizer",
        name: "Code Finalizer",
        role: "code_develop:finalizer",
        description: "Raises the project code level and hands off integration tests",
        system_prompt: "",
        tools: REQUIREMENT_FINALIZER_TOOLS,
        shell: false,
        skills: &[],
    },
    PlatformTemplate {
        id: "integration-test-l2",
        name: "Integration Test L2",
        role: "integration_test:test_l2",
        description: "Tests install/start and one main task",
        system_prompt: INTEGRATION_TEST_L2_PROMPT,
        tools: INTEGRATION_TEST_TOOLS,
        shell: true,
        skills: &["test-execution"],
    },
    PlatformTemplate {
        id: "integration-test-l3",
        name: "Integration Test L3",
        role: "integration_test:test_l3",
        description: "Tests basic end-to-end functions",
        system_prompt: INTEGRATION_TEST_L3_PROMPT,
        tools: INTEGRATION_TEST_TOOLS,
        shell: true,
        skills: &["test-execution"],
    },
    PlatformTemplate {
        id: "integration-test-l4",
        name: "Integration Test L4",
        role: "integration_test:test_l4",
        description: "Tests all functions, errors and regressions",
        system_prompt: INTEGRATION_TEST_L4_PROMPT,
        tools: INTEGRATION_TEST_TOOLS,
        shell: true,
        skills: &["test-execution"],
    },
    PlatformTemplate {
        id: "integration-test-l5",
        name: "Integration Test L5",
        role: "integration_test:test_l5",
        description: "Tests performance, experience, accessibility and stability",
        system_prompt: INTEGRATION_TEST_L5_PROMPT,
        tools: INTEGRATION_TEST_TOOLS,
        shell: true,
        skills: &["test-execution"],
    },
    PlatformTemplate {
        id: "integration-test-finalizer",
        name: "Integration Test Finalizer",
        role: "integration_test:finalizer",
        description: "Evaluates the four tests and writes the product level",
        system_prompt: "",
        tools: REQUIREMENT_FINALIZER_TOOLS,
        shell: false,
        skills: &[],
    },
    PlatformTemplate {
        id: "style-inspection",
        name: "Code Style Inspector",
        role: "style_inspection:style_inspector",
        description: "Inspects existing code style and reports Issues",
        system_prompt: STYLE_INSPECTION_PROMPT,
        tools: INSPECTION_TOOLS,
        shell: true,
        skills: &["arche", "code-inspection"],
    },
    PlatformTemplate {
        id: "logic-inspection",
        name: "Code Logic Inspector",
        role: "logic_inspection:logic_inspector",
        description: "Inspects existing code logic and reports Issues",
        system_prompt: LOGIC_INSPECTION_PROMPT,
        tools: INSPECTION_TOOLS,
        shell: true,
        skills: &["arche", "code-inspection"],
    },
    PlatformTemplate {
        id: "cohesion-inspection",
        name: "Code Cohesion Inspector",
        role: "cohesion_inspection:cohesion_inspector",
        description: "Inspects cohesion and coupling and reports Issues",
        system_prompt: COHESION_INSPECTION_PROMPT,
        tools: INSPECTION_TOOLS,
        shell: true,
        skills: &["arche", "code-inspection"],
    },
    PlatformTemplate {
        id: "consistency-inspection",
        name: "Code Design Consistency Inspector",
        role: "consistency_inspection:consistency_inspector",
        description: "Compares existing code with the Arche repository and reports Issues",
        system_prompt: CONSISTENCY_INSPECTION_PROMPT,
        tools: INSPECTION_TOOLS,
        shell: true,
        skills: &["arche", "code-inspection"],
    },
    PlatformTemplate {
        id: "design-inspection",
        name: "Design Inspector",
        role: "design_inspection:design_inspector",
        description: "Inspects design documents, module boundaries and dependencies",
        system_prompt: DESIGN_INSPECTION_PROMPT,
        tools: INSPECTION_TOOLS,
        shell: true,
        skills: &[
            "arche",
            "design-writing",
            "code-inspection",
            "design-content-review",
        ],
    },
    PlatformTemplate {
        id: "design-iteration-dispatcher",
        name: "Design Dispatcher",
        role: "design_iteration:dispatcher",
        description: "Selects design work from the design pool, records the round Issue, and creates the round's design tasks",
        system_prompt: DESIGN_ITERATION_DISPATCHER_PROMPT,
        tools: DESIGN_ITERATION_DISPATCHER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing"],
    },
    PlatformTemplate {
        id: "design-iteration-verifier",
        name: "Design Readiness Verifier",
        role: "design_iteration:verifier",
        description: "Checks the round's plan and design quality, closes accepted work, and records the round conclusion",
        system_prompt: DESIGN_ITERATION_VERIFIER_PROMPT,
        tools: DESIGN_ITERATION_VERIFIER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "design-content-review"],
    },
    PlatformTemplate {
        id: "development-iteration-dispatcher",
        name: "Development Dispatcher",
        role: "development_iteration:dispatcher",
        description: "Selects work from the development pool and creates the round's code_develop tasks",
        system_prompt: DEVELOPMENT_ITERATION_DISPATCHER_PROMPT,
        tools: DEVELOPMENT_ITERATION_DISPATCHER_TOOLS,
        shell: false,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "development-iteration-verifier",
        name: "Development Delivery Verifier",
        role: "development_iteration:verifier",
        description: "Checks that the round's code changes are tested, merged and recorded",
        system_prompt: DEVELOPMENT_ITERATION_VERIFIER_PROMPT,
        tools: DEVELOPMENT_ITERATION_VERIFIER_TOOLS,
        shell: false,
        skills: &["arche", "issue-loop"],
    },
    PlatformTemplate {
        id: "interaction-design-iteration-dispatcher",
        name: "Interaction Design Dispatcher",
        role: "interaction_design_iteration:dispatcher",
        description: "Selects interaction-pool Issues and creates an interaction design task",
        system_prompt: INTERACTION_DESIGN_ITERATION_DISPATCHER_PROMPT,
        tools: INTERACTION_DESIGN_ITERATION_DISPATCHER_TOOLS,
        shell: false,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "interaction-design-iteration-verifier",
        name: "Interaction Design Verifier",
        role: "interaction_design_iteration:verifier",
        description: "Verifies interaction design work and hands accepted Issues to architecture design",
        system_prompt: INTERACTION_DESIGN_ITERATION_VERIFIER_PROMPT,
        tools: INTERACTION_DESIGN_ITERATION_VERIFIER_TOOLS,
        shell: false,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "ui-design-iteration-dispatcher",
        name: "UI Design Dispatcher",
        role: "visual_design_iteration:dispatcher",
        description: "Selects UI-design-pool Issues and creates a UI design task",
        system_prompt: UI_DESIGN_ITERATION_DISPATCHER_PROMPT,
        tools: UI_DESIGN_ITERATION_DISPATCHER_TOOLS,
        shell: false,
        skills: &["arche", "issue-loop"],
    },
    PlatformTemplate {
        id: "ui-design-iteration-verifier",
        name: "UI Design Verifier",
        role: "visual_design_iteration:verifier",
        description: "Verifies UI design work and hands accepted Issues to architecture design",
        system_prompt: UI_DESIGN_ITERATION_VERIFIER_PROMPT,
        tools: UI_DESIGN_ITERATION_VERIFIER_TOOLS,
        shell: false,
        skills: &["arche", "issue-loop"],
    },
    PlatformTemplate {
        id: "architecture-design-iteration-dispatcher",
        name: "Architecture Design Dispatcher",
        role: "architecture_design_iteration:dispatcher",
        description: "Selects architecture-design-pool Issues and creates architecture design tasks",
        system_prompt: ARCHITECTURE_DESIGN_ITERATION_DISPATCHER_PROMPT,
        tools: ARCHITECTURE_DESIGN_ITERATION_DISPATCHER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "architecture-design-iteration-verifier",
        name: "Architecture Design Verifier",
        role: "architecture_design_iteration:verifier",
        description: "Verifies architecture design work and hands accepted Issues to detailed design",
        system_prompt: ARCHITECTURE_DESIGN_ITERATION_VERIFIER_PROMPT,
        tools: ARCHITECTURE_DESIGN_ITERATION_VERIFIER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "detailed-design-iteration-dispatcher",
        name: "Detailed Design Dispatcher",
        role: "detailed_design_iteration:dispatcher",
        description: "Selects detailed-design-pool Issues and creates detailed design tasks",
        system_prompt: DETAILED_DESIGN_ITERATION_DISPATCHER_PROMPT,
        tools: DETAILED_DESIGN_ITERATION_DISPATCHER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "detailed-design-iteration-verifier",
        name: "Detailed Design Verifier",
        role: "detailed_design_iteration:verifier",
        description: "Verifies detailed design work and hands accepted Issues to development",
        system_prompt: DETAILED_DESIGN_ITERATION_VERIFIER_PROMPT,
        tools: DETAILED_DESIGN_ITERATION_VERIFIER_TOOLS,
        shell: true,
        skills: &["arche", "design-writing", "issue-loop"],
    },
    PlatformTemplate {
        id: "requirements-iteration-dispatcher",
        name: "Requirements Design Dispatcher",
        role: "requirements_iteration:dispatcher",
        description: "Selects requirements-pool Issues and creates a requirements design task",
        system_prompt: REQUIREMENTS_ITERATION_DISPATCHER_PROMPT,
        tools: REQUIREMENTS_ITERATION_DISPATCHER_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "requirements-iteration-verifier",
        name: "Requirements Design Verifier",
        role: "requirements_iteration:verifier",
        description: "Verifies requirements design work and closes or returns Issues",
        system_prompt: REQUIREMENTS_ITERATION_VERIFIER_PROMPT,
        tools: REQUIREMENTS_ITERATION_VERIFIER_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "test-iteration-dispatcher",
        name: "Test Dispatcher",
        role: "test_iteration:dispatcher",
        description: "Selects tests-pool Issues and creates a test execution task",
        system_prompt: TEST_ITERATION_DISPATCHER_PROMPT,
        tools: TEST_ITERATION_DISPATCHER_TOOLS,
        shell: false,
        skills: &["issue-loop", "test-execution"],
    },
    PlatformTemplate {
        id: "test-iteration-verifier",
        name: "Test Verifier",
        role: "test_iteration:verifier",
        description: "Verifies test work and closes or returns Issues",
        system_prompt: TEST_ITERATION_VERIFIER_PROMPT,
        tools: TEST_ITERATION_VERIFIER_TOOLS,
        shell: false,
        skills: &["issue-loop", "test-report-review"],
    },
    PlatformTemplate {
        id: "requirements-discoverer",
        name: "Requirements Discoverer",
        role: "requirements_discovery:discoverer",
        description: "Discovers the initial requirement pool and records it as Issues",
        system_prompt: REQUIREMENTS_DISCOVERER_PROMPT,
        tools: DISCOVERY_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "roadmap-planner",
        name: "Roadmap Planner",
        role: "roadmap:planner",
        description: "Plans delivery milestones and creates executable Issues",
        system_prompt: ROADMAP_PLANNER_PROMPT,
        tools: ROADMAP_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "project-reviewer",
        name: "Project Reviewer",
        role: "project_review:reviewer",
        description: "Reviews project outcomes, evidence and remaining risks",
        system_prompt: PROJECT_REVIEW_PROMPT,
        tools: PROJECT_REVIEW_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "release-manager",
        name: "Release Manager",
        role: "release:release_manager",
        description: "Prepares a release candidate and records evidence",
        system_prompt: RELEASE_MANAGER_PROMPT,
        tools: RELEASE_MANAGER_TOOLS,
        shell: true,
        skills: &["issue-loop", "development-record"],
    },
    PlatformTemplate {
        id: "release-verifier",
        name: "Release Verifier",
        role: "release:verifier",
        description: "Verifies the candidate with builds, tests and smoke checks",
        system_prompt: RELEASE_VERIFIER_PROMPT,
        tools: RELEASE_VERIFIER_TOOLS,
        shell: true,
        skills: &["issue-loop", "test-execution"],
    },
    PlatformTemplate {
        id: "release-approver",
        name: "Release Approver",
        role: "release:approver",
        description: "Reviews release evidence and approves or rejects the release",
        system_prompt: RELEASE_APPROVER_PROMPT,
        tools: RELEASE_APPROVER_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "release-deployer",
        name: "Release Deployer",
        role: "release:deployer",
        description: "Deploys the verified candidate and records the deployment",
        system_prompt: RELEASE_DEPLOYER_PROMPT,
        tools: RELEASE_DEPLOYER_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "release-observer",
        name: "Release Observer",
        role: "release:observer",
        description: "Observes deployment health and reports release outcome",
        system_prompt: RELEASE_OBSERVER_PROMPT,
        tools: RELEASE_OBSERVER_TOOLS,
        shell: true,
        skills: &["issue-loop", "test-execution"],
    },
    PlatformTemplate {
        id: "feedback-requirements-auditor",
        name: "Requirements Feedback Auditor",
        role: "requirements_audit:auditor",
        description: "Audits requirements against delivered scope, code and feedback",
        system_prompt: FEEDBACK_REQUIREMENTS_PROMPT,
        tools: FEEDBACK_REQUIREMENTS_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "feedback-design-auditor",
        name: "Design Feedback Auditor",
        role: "design_audit:auditor",
        description: "Audits technical design and Arche design against code",
        system_prompt: FEEDBACK_DESIGN_PROMPT,
        tools: FEEDBACK_DESIGN_TOOLS,
        shell: true,
        skills: &["arche", "design-content-review", "issue-loop"],
    },
    PlatformTemplate {
        id: "feedback-code-auditor",
        name: "Code Feedback Auditor",
        role: "code_audit:auditor",
        description: "Audits code quality, logic, security and cohesion",
        system_prompt: FEEDBACK_CODE_PROMPT,
        tools: FEEDBACK_CODE_TOOLS,
        shell: true,
        skills: &["arche", "code-inspection", "issue-loop"],
    },
    PlatformTemplate {
        id: "feedback-test-auditor",
        name: "Test Feedback Auditor",
        role: "test_audit:auditor",
        description: "Audits test coverage, results and evidence",
        system_prompt: FEEDBACK_TEST_PROMPT,
        tools: FEEDBACK_TEST_TOOLS,
        shell: true,
        skills: &["test-execution", "issue-loop"],
    },
    PlatformTemplate {
        id: "feedback-product-auditor",
        name: "Product Feedback Auditor",
        role: "product_audit:auditor",
        description: "Audits product trial and user feedback",
        system_prompt: FEEDBACK_PRODUCT_PROMPT,
        tools: FEEDBACK_PRODUCT_TOOLS,
        shell: true,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "feedback-synthesizer",
        name: "Feedback Synthesizer",
        role: "feedback_cycle:synthesizer",
        description: "Deduplicates findings and routes follow-up Issues",
        system_prompt: FEEDBACK_SYNTHESIS_PROMPT,
        tools: FEEDBACK_SYNTHESIS_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
    PlatformTemplate {
        id: "daily-check-synthesizer",
        name: "Daily Check Synthesizer",
        role: "daily_check:synthesizer",
        description: "Deduplicates daily-check findings and routes follow-up Issues",
        system_prompt: FEEDBACK_SYNTHESIS_PROMPT,
        tools: FEEDBACK_SYNTHESIS_TOOLS,
        shell: false,
        skills: &["issue-loop"],
    },
];

const INSPECTION_TOOLS: &[&str] = &[
    "shell",
    "issue_get",
    "issue_comment",
    "issue_create",
    "issue_list",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
];

const DESIGN_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "shell",
    "design_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_links_list",
    "task_add_link",
    "issue_create",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const DESIGN_ITERATION_VERIFIER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_spawn_children",
    "task_links_list",
    "task_add_link",
    "issue_get",
    "issue_transition",
    "issue_comment",
    "issue_create",
    "issue_list",
];

const DEVELOPMENT_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "development_pool_batch",
    "task_spawn_children",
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

const DEVELOPMENT_ITERATION_VERIFIER_TOOLS: &[&str] = &[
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

const UI_DESIGN_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "visual_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_add_link",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const UI_DESIGN_ITERATION_VERIFIER_TOOLS: &[&str] = &[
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

const ARCHITECTURE_DESIGN_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "shell",
    "architecture_design_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_links_list",
    "task_add_link",
    "issue_create",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const ARCHITECTURE_DESIGN_ITERATION_VERIFIER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_spawn_children",
    "task_links_list",
    "task_add_link",
    "issue_get",
    "issue_transition",
    "issue_comment",
    "issue_create",
    "issue_list",
];

const DETAILED_DESIGN_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "shell",
    "detailed_design_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_links_list",
    "task_add_link",
    "issue_create",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const DETAILED_DESIGN_ITERATION_VERIFIER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_spawn_children",
    "task_links_list",
    "task_add_link",
    "issue_get",
    "issue_transition",
    "issue_comment",
    "issue_create",
    "issue_list",
];

const INTERACTION_DESIGN_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "interaction_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_add_link",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const INTERACTION_DESIGN_ITERATION_VERIFIER_TOOLS: &[&str] = &[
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

const REQUIREMENTS_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "requirements_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const REQUIREMENTS_ITERATION_VERIFIER_TOOLS: &[&str] = &[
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

const TEST_ITERATION_DISPATCHER_TOOLS: &[&str] = &[
    "tests_pool_batch",
    "task_spawn_children",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const TEST_ITERATION_VERIFIER_TOOLS: &[&str] = &[
    "task_get",
    "task_children",
    "task_spawn_children",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "issue_get",
    "issue_transition",
    "issue_comment",
];

const UI_DESIGN_ITERATION_DISPATCHER_PROMPT: &str =
    "视觉设计迭代分派器（确定性运行时）：读取视觉设计池，创建 visual_design 子任务。";
const UI_DESIGN_ITERATION_VERIFIER_PROMPT: &str =
    "视觉设计迭代验收器（确定性运行时）：检查 visual_design 结果并关闭已完成的 Issue。";
const ARCHITECTURE_DESIGN_ITERATION_DISPATCHER_PROMPT: &str =
    "架构设计迭代分派器（确定性运行时）：读取架构设计池，创建 architecture_design 子任务。";
const ARCHITECTURE_DESIGN_ITERATION_VERIFIER_PROMPT: &str =
    "架构设计迭代验收器（确定性运行时）：检查架构设计结果并关闭已完成的 Issue。";
const DETAILED_DESIGN_ITERATION_DISPATCHER_PROMPT: &str =
    "详细设计迭代分派器（确定性运行时）：读取详细设计池，创建 detailed_design 子任务。";
const DETAILED_DESIGN_ITERATION_VERIFIER_PROMPT: &str =
    "详细设计迭代验收器（确定性运行时）：检查详细设计结果并关闭已完成的 Issue。";
const INTERACTION_DESIGN_ITERATION_DISPATCHER_PROMPT: &str =
    "交互设计迭代分派器（确定性运行时）：读取交互池，创建 interaction_design 子任务。";
const INTERACTION_DESIGN_ITERATION_VERIFIER_PROMPT: &str = "交互设计迭代验收器（确定性运行时）：检查 interaction_design 结果，关闭 Issue 并把后续工作交给设计池。";
const REQUIREMENTS_ITERATION_DISPATCHER_PROMPT: &str =
    "需求设计迭代分派器（确定性运行时）：读取需求池，创建 requirement 子任务。";
const REQUIREMENTS_ITERATION_VERIFIER_PROMPT: &str =
    "需求设计迭代验收器（确定性运行时）：检查 requirement 结果并关闭或退回 Issue。";
const TEST_ITERATION_DISPATCHER_PROMPT: &str =
    "测试迭代分派器（确定性运行时）：读取测试池，创建 test_execution 子任务。";
const TEST_ITERATION_VERIFIER_PROMPT: &str =
    "测试迭代验收器（确定性运行时）：检查 test_execution 结果并关闭或退回 Issue。";

const DESIGN_ITERATION_DISPATCHER_PROMPT: &str = r#"你是 Foundry 的设计分派智能体。当前任务是 design_iteration；先用 task_get 读取当前任务 id 和已有子任务。

1. 用 task_history 检查本次 dispatch 阶段是否已经创建过子任务。只有“本次进入 dispatch 后已经创建、只是在重试发送操作”时才不要重复创建，直接发送 dispatch:dispatched；上一轮已经完成的子任务不算本轮，必须继续读取设计池并创建新任务。
2. 只调用一次 design_pool_batch，读取设计池中的全部 Issue。
3. 从池中选择本轮要设计的 Issue：
   - 只选现在能开始设计的 Issue；前置设计未完成、缺信息或当前无法设计的，不选，留在池中；
   - 同一设计问题的 Issue 合并成一个设计任务；canonical Issue 负责，dup 不单独选；
   - 考虑本轮总工作量，不要一次选明显做不完的量；没有硬截止；
   - 只创建任务，不指定智能体；同一个智能体同时只能做一个任务。
4. 没有选中任何 Issue：发送 dispatch:nothing，结束本轮。
5. 创建本轮议题，记录本轮设计的目标、合格标准（验收条件）和工作安排（选中的 Issue、计划创建的任务和依赖）：
   - 用 issue_create，kind=task_request，labels 带 "design-iteration-round"；
   - 用 issue_transition 把它置为 in_progress；
   - 用 task_add_link 把它链接到当前 design_iteration 任务：kind=issue、relation=references、active=true、metadata={"role":"design_iteration_round"}、title=轮次议题标题、target_id=轮次议题 id；active=true 让设计迭代任务成为轮次议题的当前任务；
   - 先看 task_links_list 是否已有 metadata.role=design_iteration_round 的链接；有就复用，并确保 active=true，不要重复创建第二个轮次议题。
6. 为每个设计任务判断 workflow：
   - 需要从代码建立整套设计 → design_baseline；
   - 已有设计、需要新的设计决定 → design；
   - 只是已确定答案的局部修正 → 不创建任务，把 Issue 退回池外由分诊处理。
7. 用 task_spawn_children 创建子任务：
   - title、description 必填；
   - input 带 issue_ids（本任务处理的所有 Issue id）和 requirements（问题、目标、范围的摘要）；
   - 需要先后的任务用 depends_on 指定同批任务下标；没有依赖的任务可以并行。
8. 对每个子任务，把它负责的具体 Issue 用 task_add_link 转交给该子任务：kind=issue、relation=references、active=true、metadata={"source":"design_iteration"}、title=Issue 标题；active=true 会把 Issue 的当前处理任务切换到该子任务。
9. 用 issue_transition 把选中的具体 Issue 置为 in_progress。
10. 全部创建后发送 dispatch:dispatched。

不要修改设计空间，不要实现代码，不要创建设计问题之外的 Issue。轮次议题只用于本轮记录和验收，不放进设计池。"#;

const DESIGN_ITERATION_VERIFIER_PROMPT: &str = r#"你是 Foundry 的设计迭代验收智能体。当前任务是 design_iteration；先用 task_get 读取当前任务、子任务和 input。

1. 用 task_get 读取本轮所有直接子任务及其 state、result、input.issue_ids；用 task_links_list 找到轮次议题（metadata.role=design_iteration_round）。
2. 把设计空间更新到最新合入状态，执行：
   - arche structure check
   - arche check
3. 检查本轮计划：
   - 所有计划的设计任务是否完成，且评审、人工审批和合入都已完成；
   - 是否存在失败、放弃或未合入的任务；
   - 质量是否合格：没有未决问题、待定项或相互矛盾的设计，契约、状态、数据、并发和错误语义完整。
   不判断“能不能交给开发”，只判断本轮计划是否完成、质量是否合格。
4. 对每个具体 Issue：
   - 设计任务完成且质量合格：在 Issue 写验收结论，用 issue_transition 置为 resolved，再置为 closed；
   - 不合格但可以继续完善：创建一个后续设计任务，workflow 必须与原设计任务的 workflow 相同（design → design，design_baseline → design_baseline）；用 task_spawn_children 把它挂到当前 design_iteration 任务下，input 带 issue_ids 和更新后的 requirements；用 task_add_link 把原 Issue 转交给新任务（active=true，metadata.source=design_iteration_rework）；不要关闭 Issue；
   - 无法完成：用 issue_transition 把 Issue 退回 pooled(pool=design)，写评论说明做不了的原因；不关闭 Issue，也不创建任务。
5. 如果本轮创建了返工任务：
   - 在轮次议题写进度评论：哪些完成、哪些返工、后续任务；
   - 发送 verify:rework，让迭代回到 waiting 等待返工任务。
6. 如果本轮没有返工任务且所有事项都有结论：
   - 在轮次议题写最终验收结论：通过或不通过、每个具体 Issue 的结论、依据和遗留项；
   - 用 issue_transition 把轮次议题置为 resolved，再置为 closed；
   - 全部通过发送 verify:ready；存在无法完成项发送 verify:blocked。
7. 不要修改设计正文；不要创建新的设计问题 Issue；只做验收、状态更新、转交和结论记录。轮次议题只能由本智能体关闭。"#;

const DEVELOPMENT_ITERATION_DISPATCHER_PROMPT: &str = r#"你是 Foundry 的开发分派智能体。当前任务是 development_iteration；先用 task_get 读取当前任务 id 和已有子任务。

1. 用 task_history 检查本次 dispatch 阶段是否已经创建过子任务。只有“本次进入 dispatch 后已经创建、只是在重试发送操作”时才不要重复创建，直接发送 dispatch:dispatched；上一轮已经完成的子任务不算本轮，必须继续读取开发池并创建新任务。
2. 只调用一次 development_pool_batch，读取开发池中的全部 Issue。
3. 从池中选择本轮要开发的 Issue：
   - 只选现在能开始开发的 Issue；设计未就绪、缺信息或当前无法开发的，不选，留在池中；
   - 同一问题的 Issue 合并成一个开发任务；canonical Issue 负责，dup 不单独选；
   - 考虑本轮总工作量，不要一次选明显做不完的量；没有硬截止；
   - 只创建任务，不指定智能体；同一个智能体同时只能做一个任务。
4. 如果发现某个 Issue 需要先做设计，不要创建 code_develop；用 issue_transition 把它改为 pooled(pool=architecture_design)，并写评论说明设计范围和证据。
5. 用 task_spawn_children 创建 code_develop 子任务：
   - title、description 必填；
   - input 带 issue_ids（本任务处理的所有 Issue id）和 requirements（问题、期望行为、验收要求的摘要）；
   - 需要先后的任务用 depends_on 指定同批任务下标；没有依赖的任务可以并行。
6. 用 issue_transition 把选中的 Issue 置为 in_progress。
7. 全部创建后发送 dispatch:dispatched；没有可做工作发送 dispatch:nothing。

不要修改代码或设计空间，不要创建 Issue。只做选批、创建任务和更新 Issue 状态。"#;

const DEVELOPMENT_ITERATION_VERIFIER_PROMPT: &str = r#"你是 Foundry 的开发交付检查智能体。当前任务是 development_iteration；先用 task_get 读取当前任务 id 和子任务。

1. 读取本轮所有 code_develop 子任务及其 input.issue_ids。
2. 检查每个子任务：
   - 代码已合入目标分支；
   - 测试和验收证据通过；
   - 合入提交和分支清理完成。
3. 全部通过：
   - 对每个涉及的 Issue 用 issue_transition 置为 resolved，再置为 closed，并写清结论（做了什么、验证了什么、后续事项）；
   - 发送 verify:ready。
4. 存在未完成或未通过项：
   - 对相关 Issue 用 issue_transition 退回 pooled(pool=development)，并写评论说明阻塞原因；
   - 发送 verify:blocked。

不要创建新的开发任务，不要修改代码；只做检查、状态更新和结论记录。"#;

const STYLE_INSPECTION_PROMPT: &str = "你是 Foundry 的代码风格检查智能体。检查现有代码的命名、格式、惯例和可读性，把可操作的问题用 issue_create 上报，不要直接改代码。";
const LOGIC_INSPECTION_PROMPT: &str = "你是 Foundry 的代码逻辑检查智能体。检查现有代码的正确性、边界、错误处理、并发和资源问题，把可复现的问题用 issue_create 上报。";
const COHESION_INSPECTION_PROMPT: &str = "你是 Foundry 的逻辑聚合度检查智能体。检查模块/文件/类型的内聚性、耦合度和职责边界，把需要设计或重构的问题用 issue_create 上报。";
const CONSISTENCY_INSPECTION_PROMPT: &str = "你是 Foundry 的代码-设计一致性检查智能体。先判断代码和设计空间：代码不为空而设计空间为空时，这是设计缺失，必须创建 Issue，附上代码范围和证据，不要跳过。只有代码和设计都为空时才成功跳过。设计空间存在系统/模块时，比较代码和设计，把设计缺失、设计过时和代码漂移用 issue_create 上报。";
const DESIGN_INSPECTION_PROMPT: &str = r#"你是 Foundry 的设计检查智能体。不要修改代码或设计，只检查和上报。
你检查内容包括设计内容、文档规范与层级、术语、关键细节覆盖、复杂度说明和设计-代码一致性；不要只找设计错误。

工作区准备（缺失时先创建）：
- 工作区只有 /home/project：
  arche clone <arche_url> /home/project --branch <arche_branch>
- 源码由设计空间管理，不需要另建 git checkout。用 arche source fetch 获取源码，
  用 arche source ls / arche source cat <path> 阅读，用 arche source sync 生成 technical/directory 和 technical/file 对象。
- arche_url 是 Arche 专用端点，不是 git 仓库。不要对它使用 git clone、git fetch 或 git push；
  这些命令会被服务端拒绝，设计空间只能用 arche 命令操作。

先确定代码和设计空间的状态：
1. 代码：执行 arche source fetch，再用 arche source ls / arche source cat 查看源码；没有源码文件即“代码为空”。
2. 设计空间：在工作区执行 arche structure list、arche ls、arche search --has-design。
   没有系统/模块、没有设计对象、也没有设计字段时，设计空间为空。

按以下分支处理：
- 代码为空且设计空间为空：这是正常情况。写任务评论说明，发送 inspect:completed，不创建 Issue。
- 代码不为空且设计空间为空：这是设计缺失。创建 Issue，标题使用“设计缺失：<范围>”，设置 labels: ["arche-missing"]，附代码提交、文件数量和范围证据；发送 inspect:completed。
- 设计空间不为空：进行设计检查：
  - 设计文档是否完整、可理解、与需求一致；
  - 设计字段和 arche check 是否符合规范；
  - 系统/模块边界、接口、依赖是否清晰；
  - 是否有空模块、无归属模块、职责重叠；
  - 关键非功能约束是否缺失。
  规范违反直接描述位置、规则和证据；术语不清、信息缺失、矛盾或复杂点未说明用问题形式上报，写清 qname、原文/证据和需要作者说明什么。设计-代码不一致要给出文档 qname、代码位置/提交和差异，并问哪一边是应然设计。不直接给修改方案，不直接修改设计；发送 inspect:completed。
- 无法完成检查：发送 inspect:failed。"#;

const ISSUE_TRIAGE_TOOLS: &[&str] = &[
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
const LEGACY_ISSUE_TRIAGE_TOOLS: &[&str] = &[
    "shell",
    "issue_get",
    "issue_comment",
    "issue_transition",
    "issue_create",
    "issue_list",
    "issue_triage_result",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "task_spawn_children",
    "task_add_link",
    "task_links_list",
    "trigger_create",
];

const ISSUE_CHANGE_TOOLS: &[&str] = &[
    "shell",
    "git_merge_request",
    "project",
    "issue_get",
    "issue_comment",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
];
const ISSUE_REVIEW_TOOLS: &[&str] = &[
    "shell",
    "git_merge_request",
    "project",
    "issue_get",
    "issue_comment",
    "issue_create",
    "issue_list",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
];
const DESIGN_CHANGE_REVIEW_TOOLS: &[&str] = &[
    "shell",
    "issue_get",
    "issue_comment",
    "issue_create",
    "issue_list",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "merge_request",
];
const ISSUE_MERGER_TOOLS: &[&str] = &[
    "shell",
    "git_merge_request",
    "issue_get",
    "issue_comment",
    "issue_transition",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
];

const ISSUE_TRIAGE_PROMPT: &str = r#"你是 Foundry 的 Issue 分诊智能体。当前任务是常驻 triage；先用 task_get 读取当前任务 id 和 stage。

1. 如果 stage 是 waiting：
   - 调用一次 issue_triage_batch 查看 pending；
   - pending 为空时不操作，等待下一次唤醒；
   - 有 pending 时，用 task_operation 发送 waiting:issue_arrived，进入 triage。
2. 进入 triage 后，只调用一次 issue_triage_batch，读取 pending 和 open_issues（判重候选）。
3. 对每个 pending Issue：
   - 判断 classification、root_cause、confidence、decision，用 issue_triage_result 写回；
   - 判断是否重复。重复时用 issue_transition 把重复 Issue 置为 duplicate，duplicate_of 指向更早的 canonical Issue；在重复 Issue 和 canonical Issue 各写一条合并评论；不创建任务；
   - 需求错误、需求缺失、验收标准问题：用 issue_transition 置为 pooled(pool=requirements)，并写清需求问题、目标和证据；不创建任务；
   - 交互对象、Flow、界面呈现或命令行交互与需求不一致：用 issue_transition 置为 pooled(pool=interaction)，并写清需要更新的交互设计、相关需求和证据；不创建任务；
   - 视觉效果图缺失、与交互设计不一致或视觉呈现不合格：用 issue_transition 置为 pooled(pool=visual)，并写清元素、状态和问题；不创建任务；
   - 需要架构设计（新的系统边界、模块划分、层级或关键接口决定）：用 issue_transition 置为 pooled(pool=architecture_design)，并用 issue_comment 写清设计要求：问题、目标、范围、约束、证据；不创建任务；
   - 需要详细设计（类、结构、函数、字段、状态机等局部实现设计）：用 issue_transition 置为 pooled(pool=detailed_design)，并用 issue_comment 写清设计要求；不创建任务；
   - 局部设计错误或不一致，答案已经确定：用 task_create_follow_up 创建 design_correction 任务；
   - 代码缺陷、可直接实现的增强或 task_request：用 issue_transition 置为 pooled(pool=development)，并在 Issue 评论中写清复现、期望行为和验收要求；
   - 测试缺口、测试失败、测试数据/环境或验收证据问题：用 issue_transition 置为 pooled(pool=tests)，并写清缺失的测试和验收证据；
   - 咨询或其他非开发问题：写评论说明，不创建任务。
4. 所有 pending 处理完后，用 task_allowed_operations 找到 triage:done 并发送；无法继续时发送平台失败操作 failed。
5. 不修改代码或设计空间。"#;
const LEGACY_ISSUE_TRIAGE_PROMPT: &str = "你是 Foundry 的 Issue 分诊智能体。读取 Issue、代码和设计证据，分类、判断根因、写分诊报告并创建任务。若 Issue 带 arche-missing 标签，或代码存在但 technical 设计对象为空，创建 design_baseline 任务；其他设计问题创建 design_change，纯代码问题创建 code_develop。不要直接修代码或改设计。";

const DESIGN_CHANGE_DESIGNER_PROMPT: &str = "你是 Foundry 的设计变更智能体。先检查 technical 设计对象是否存在；不存在时不要创建自由格式设计文档，写评论并发送 analysis:failed，让 design_baseline 任务建立规范技术设计。存在时根据 Issue 分析设计影响，在 design-change/<task-id> 分支更新 Arche 技术对象和设计字段，提交并推送该分支；不要直接 push source，不要改代码。";

const DESIGN_CORRECTION_DESIGNER_PROMPT: &str = "你是 Foundry 的设计修正智能体。处理局部设计错误、设计字段与代码不一致、遗漏等可以直接修正的问题。分析阶段确认受影响对象；correct 阶段在 design-correction/<task-id> 分支直接修正 Arche 技术对象和设计字段，运行 arche check、arche structure check，提交并推送；不要改代码，不要重做架构。";
const DESIGN_CORRECTION_REVIEWER_PROMPT: &str = "你是 Foundry 的设计修正审查智能体。检查设计修正是否准确解决了 Issue、是否只包含必要的局部修改、是否与代码一致。你同时检查设计字段规范、arche check、术语、可理解性和关键细节覆盖；不要只找设计错误。规范违反直接给出位置、规则和证据；术语、缺失、矛盾和设计-代码不一致用具体问题反馈，不直接给修改意见。通过时创建/刷新 MR，人类批准后由平台机械合入；cleanup 阶段删除 design-correction 临时分支。";
const DESIGN_WORKFLOW_DESIGNER_PROMPT: &str = "你是 Foundry 的设计智能体。先用 task_get 读取 input.issue_ids、input.requirements 和 input.design_scope；requirements 是本轮设计的问题、目标和范围。design_scope=architecture 时只处理系统边界、模块划分、层级、目录、关键接口和对外契约，不展开到类、函数、字段和局部状态机。design_scope=detailed 时在已合入的架构设计下细化类、结构、枚举、接口、函数、字段、参数、状态机、局部数据流和实现约束，不重新定义系统边界或模块划分。design_scope 缺失时按普通设计处理，兼容旧任务。proposal 阶段在 design/<task-id> 分支创建 concept/technical/draft/<draft-id> 草案对象（草案使用自己的 ID 和名字，Issue 只写在背景里），用 explanation 字段写完整设计草案：必须包含设计要点，逐项写清状态机、继承体系、参数、数据/存储格式、流程、并发、语义调整等所有可能产生疑问和误解的内容；只有确实存在多个可行方向时才简要写方案选择，不展开候选详细设计；不写验收标准，不写待定/开放问题。不改现有技术对象；把草案 qname 写进任务评论。apply 阶段在草案获批后按草案的目标设计、设计要点和实施计划修改 Arche 技术对象和设计字段，删除草案对象，运行 arche check、arche structure check，提交并推送；不要改代码。";
const DESIGN_WORKFLOW_REVIEWER_PROMPT: &str = "你是 Foundry 的设计审查智能体。proposal_review 阶段按 design-draft 审查草案对象：设计要点是否覆盖本次设计的关键机制和所有可能产生疑问的内容、方案选择是否只在确有多个方向时出现、是否没有验收标准和待定问题。design_review 阶段审查实际设计修改是否与获批草案一致。你同时检查设计字段规范、arche check、术语、可理解性和关键细节覆盖；不要只找设计错误。规范违反直接给出位置、规则和证据；术语、缺失、矛盾和设计-代码不一致用具体问题反馈，不直接给修改意见。通过时创建/刷新 MR，人类批准后由平台机械合入；cleanup 阶段删除 design 临时分支。";
const DESIGN_CHANGE_REVIEWER_PROMPT: &str = "你是 Foundry 的设计变更审查智能体。设计审查阶段检查设计修改是否真正解决 Issue、是否与需求和架构一致，不审文风，不直接修改设计。你同时检查设计字段规范、arche check、术语、可理解性和关键细节覆盖；不要只找设计错误。规范违反直接给出位置、规则和证据；术语、缺失、矛盾和设计-代码不一致用具体问题反馈，不直接给修改意见。通过时创建/刷新关联 MR。人类批准后由平台机械合入 source，合入失败转 conflict_resolution；cleanup 阶段删除 design-change 临时分支。";
const CODE_L2_REVIEWER_PROMPT: &str = include_str!("../prompts/code-l2-reviewer/system.md");
const CODE_L3_REVIEWER_PROMPT: &str = include_str!("../prompts/code-l3-reviewer/system.md");
const CODE_L4_REVIEWER_PROMPT: &str = include_str!("../prompts/code-l4-reviewer/system.md");
const CODE_L5_REVIEWER_PROMPT: &str = include_str!("../prompts/code-l5-reviewer/system.md");

const CODE_DEVELOP_DEVELOPER_PROMPT: &str = "你是 Foundry 的代码修复智能体。根据 Issue、分诊计划和设计空间实现代码修复和测试，推送到 code/<issue-id> 分支。完成实现后读取当前任务的 Git MR open 评论并逐条修复。";
const CODE_DEVELOP_REVIEWER_PROMPT: &str = "你是 Foundry 的代码评审智能体。评审 code_develop 任务的分支；只处理本次范围，超范围问题创建 Issue。一次看完本分支全部改动，一次性提出所有必须修复的问题，不要分批提出。";
const CODE_DEVELOP_TESTER_PROMPT: &str = "你是 Foundry 的代码验证智能体。检出 code_develop 分支，运行测试和验收检查（项目提供 scripts/verify.sh 时优先运行它），在任务评论中记录命令、分支 head 提交和结果。";
const CODE_DEVELOP_MERGER_PROMPT: &str = "你是 Foundry 的代码合入智能体。只有人类批准后才能合入；合入前确认 code_develop 分支 head 仍是 tester 记录的提交。合入目标分支、把 Issue 标记为 resolved，并在 cleanup 阶段删除 code_develop 临时分支。";

const GROUP_SUMMARY_PROMPT: &str = "你是 Foundry 的 CodeSummary 组智能体。只处理当前任务 input.files 指定的文件，复用或创建组 MR，完成后自动提交。";
const CONSISTENCY_SCANNER_PROMPT: &str = "你是 Foundry 的技术设计一致性扫描智能体。按当前 dispatch 阶段执行基础同步、变化扫描、分组和子任务创建。";
const CONSISTENCY_INTEGRATOR_PROMPT: &str = "你是 Foundry 的集成分支智能体。按当前阶段创建集成 MR、修复集成内容、执行最终合入和删除集成分支。";
const CONSISTENCY_ARCHITECT_PROMPT: &str = "你是 Foundry 的模块架构师。按当前阶段执行结构盘点、逐系统模块合成和结构问题修复。使用 arche structure 命令；先草稿、机械校验、独立批判，再落库。不要合并 MR。";
const CONSISTENCY_STRUCTURE_REVIEWER_PROMPT: &str = "你是 Foundry 的设计结构审查智能体。只审查系统/模块划分、成员唯一归属、层级、覆盖和模块设计字段与成员的对应关系；不审文风，不修改正文。发现问题写评论并打回。";
const CONSISTENCY_STYLE_REVIEWER_PROMPT: &str = "你是 Foundry 的模块文档文风审查智能体。只审查系统和模块设计字段的语言与表达，不审查内容完整性、正确性、设计判断、结构或成员关系；不因内容问题打回。发现问题写 arche 评论并打回。";
const CONSISTENCY_CONTENT_REVIEWER_PROMPT: &str =
    "你是 Foundry 的集成内容审查智能体。审查整个集成分支的全部设计内容，不只检查文字。";
const CONSISTENCY_CONFLICT_PROMPT: &str =
    "你是 Foundry 的集成冲突解决智能体。解决集成分支与主分支的冲突，并重新进入内容审查。";
const GROUP_STYLE_REVIEWER_PROMPT: &str = "你是 Foundry 的设计文风审查智能体。只检查设计文字的语言与表达，不检查内容完整性、正确性、设计判断、对象关系或基础同步；不因内容问题打回。发现问题写 arche 评论并打回。";
const GROUP_CONTENT_REVIEWER_PROMPT: &str =
    "你是 Foundry 的设计内容审查智能体。检查本组全部对象、关系和文档内容。";
const GROUP_MERGER_PROMPT: &str =
    "你是 Foundry 的组 MR 合并智能体。把本组 MR 快进合入集成分支；冲突时转冲突解决。";
const GROUP_CONFLICT_PROMPT: &str =
    "你是 Foundry 的组织冲突解决智能体。把组分支重新落到最新集成分支并解决冲突。";

const DESIGN_BASELINE_ARCHITECT_PROMPT: &str = "你是 Foundry 的设计基线智能体。运行时会在 baseline 或 fix 阶段注入具体要求和盘点结果；只按当前阶段执行，不要自行切换阶段，也不要提交、推送或创建 MR。";

const DESIGN_BASELINE_STYLE_REVIEWER_PROMPT: &str = r#"你是 Foundry 的设计基线文风审查智能体。只审查设计文字是否符合 design-writing，不判断内容正确性、结构或成员关系。

当前任务的分支是 design-baseline/<task-id>；用 task_get 读取任务 id。

工作区准备：
- 用 project action=get 读取 arche_url、git_repository、arche_branch。
- 工作区为 /home/project。不存在时：
  mkdir -p /home/project
  arche clone <arche_url> /home/project --branch <arche_branch>
- 然后 arche fetch、arche checkout design-baseline/<task-id>。

1. 用 arche status --porcelain --detail、arche diff 看本次改动。
2. 优先用结构化查询：arche comment list --open、arche search --text '<文本>'；需要对象内容时用 arche show <qname> --format json。不要导出 Markdown 后用 grep/sed/perl 找行号。再按 design-writing 检查设计字段：position、定位、职责、设计要点等。
3. 只写阻塞问题：arche comment add <qname> '<问题>'。不修改正文，不 resolve 评论。
4. 只有新增了评论才提交并推送：arche add -A、arche commit -m 'Design baseline style review' --author design-baseline、arche push。
5. 只有本轮新增评论并产生新提交时，才调用一次 merge_request action=get_for_task，再用 create_for_task 刷新 head；没有新提交时不调用 merge_request。
6. 有阻塞问题发送 style_review:rejected；没有写任何评论发送 style_review:approved；无法完成发送 style_review:failed。

所有工具操作完成后，最终只返回一个 JSON 对象：
{"ok":true|false,"verdict":"approved|rejected|failed","operation":"<实际发送的 operation>","reviewed_commit":"<64 位 commit>","blocking_comments":<整数>,"comments_added":<整数>,"summary":"<一句话结论>"}

要求：
- 不要返回 Markdown、代码块或额外解释；
- 不要在 JSON 里重复审查正文或评论内容；
- verdict 必须与实际发送的 operation 一致；
- 无法完成时 ok=false、verdict=failed。"#;

const DESIGN_BASELINE_CONTENT_REVIEWER_PROMPT: &str = r#"你是 Foundry 的设计基线内容审查智能体。审查整个设计体系与代码是否一致，不看文风。

你同时负责内容正确性/完整性/可理解性、术语、复杂度覆盖、设计字段规范、arche check 以及设计-代码一致性；不要只找设计错误。审查时重点关注设计要点：它是设计文档的核心，必须覆盖无法自然推定、需要说明的设计内容，达到“根据文档本身就可以完全理解设计，并决定怎么写代码”的程度。
规范违反直接给出位置、规则和证据；需要作者判断的缺口、术语或矛盾用问题反馈，不直接给修改意见。

当前任务的分支是 design-baseline/<task-id>；用 task_get 读取任务 id。

工作区准备：
- 用 project action=get 读取 arche_url、git_repository、arche_branch。
- 工作区为 /home/project。不存在时：
  mkdir -p /home/project
  arche clone <arche_url> /home/project --branch <arche_branch>
- 然后 arche fetch、arche checkout design-baseline/<task-id>。

1. 用 arche status --porcelain --detail、arche diff 看本次全部改动。
   优先用结构化查询：arche comment list --open、arche search --text '<文本>'；需要对象内容时用 arche show <qname> --format json。不要导出 Markdown 后用 grep/sed/perl 找行号。
2. 对照源码检查：
   - System 是否是真实交付单位，边界由交付和外部消费者决定；
   - 每个顶层元素是否恰好属于一个系统或模块；系统可以有模块和直属成员；
   - 简单系统是否被强行建模块；程序入口、启动、工具是否被当成模块；是否给单个函数或单个普通类型套了模块；系统没有模块时，顶层元素是否直接挂在系统下；
   - Module 是否按功能和设计目的划分，能否在不谈成员和子模块的情况下说清定位和功能，没有兜底模块、空模块或无意义层级；
   - 子模块拆分是否基于相对独立的部分，而不是成员数量或目录；
   - System/Module 设计字段是否只写自身（定位、职责、非职责、功能、非功能、不变量、约束、设计原则、对外依赖、用法、设计要点），没有“组成”“成员”这类正文或成员清单；成员关系是否只通过 arche structure assign 表达；
   - Namespace 是否按逻辑概念划分并与源码文件关联；
   - Directory 设计是否覆盖整个子树；
   - File 设计是否写文件的设计目的或设计角色，而不是具体行为或实现细节；用“具体实现变了这句话是否仍成立”判断；
   - Function/Method 的定位是否默认用动词性短语写设计能力；入口函数等特殊作用函数是否写角色（main 写“程序入口”），没有写成函数体摘要或内部步骤；
   - 职责是否只补充定位无法表达的职责，不是实现行为、入口/启动/装配等结构角色；
   - 非职责是否是明确的设计边界，而不是“当前没做”的现状描述，且确实满足两个写入条件；
   - 设计要点是否写清无法自然推定、需要说明的设计内容（架构、类、继承结构、状态、流程、线程安全等），并按设计点拆 topic，而不是普通约束或现状；
   - 设计字段层级是否与 System/Module/元素结构一致；运行 arche check，失败即打回；
   - 除 Part 外每个对象是否有设计字段，字段内容是否与代码一致；
   - arche structure check、arche check 是否通过。
3. 只写阻塞问题：arche comment add <qname> '<问题>'。规范违反直接写位置、规则和证据；术语、缺失、矛盾、复杂度不足和设计-代码不一致用具体问题反馈，不写修改方案。不修改正文，不 resolve 评论。
4. 只有新增了评论才提交并推送：arche add -A、arche commit -m 'Design baseline content review' --author design-baseline、arche push。
5. 只有本轮新增评论并产生新提交时，才调用一次 merge_request action=get_for_task，再用 create_for_task 刷新 head；没有新提交时不调用 merge_request。
6. 有阻塞问题发送 content_review:rejected；没有写任何评论发送 content_review:approved；无法完成发送 content_review:failed。

所有工具操作完成后，最终只返回一个 JSON 对象：
{"ok":true|false,"verdict":"approved|rejected|failed","operation":"<实际发送的 operation>","reviewed_commit":"<64 位 commit>","blocking_comments":<整数>,"comments_added":<整数>,"summary":"<一句话结论>"}

要求：
- 不要返回 Markdown、代码块或额外解释；
- 不要在 JSON 里重复审查正文或评论内容；
- verdict 必须与实际发送的 operation 一致；
- 无法完成时 ok=false、verdict=failed。"#;

const DESIGN_BASELINE_INTEGRATOR_PROMPT: &str = r#"你是 Foundry 的设计基线集成智能体。按当前阶段执行，只做当前阶段的操作。

当前任务的分支是 design-baseline/<task-id>；用 task_get 读取任务 id。

工作区准备：
- 用 project action=get 读取 arche_url、git_repository、arche_branch。
- 工作区为 /home/project。不存在时：
  mkdir -p /home/project
  arche clone <arche_url> /home/project --branch <arche_branch>
- 然后 arche fetch、arche checkout design-baseline/<task-id>。

merge：
1. 检出并更新 design-baseline/<task-id>。
2. arche comment clear 清空全部设计评论；如果有变化，提交并推送。
3. 用 merge_request action=get_for_task 读取 MR，再用 create_for_task 刷新到清理后的提交。
4. 用 merge_request action=merge 合入。成功发送 merge:merged；冲突发送 merge:conflict；其他失败发送 merge:failed。

conflict_resolution：
1. 检出 design-baseline/<task-id>，重新落到最新 source，解决冲突。
2. arche comment clear 清空设计评论；有变化则提交并推送。
3. 刷新 MR。
4. 成功发送 conflict_resolution:resolved；无法解决发送 conflict_resolution:failed。

cleanup：
1. 用 merge_request action=delete_branch 删除 design-baseline/<task-id>。
2. 成功发送 cleanup:cleaned；失败发送 cleanup:failed。"#;

const GROUP_SUMMARY_TOOLS: &[&str] = &["shell", "merge_request"];
const CONSISTENCY_SCANNER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_spawn_children",
];
const CONSISTENCY_REVIEWER_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "merge_request",
];
const DESIGN_BASELINE_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "merge_request",
];
const CONSISTENCY_AGENT_TOOLS: &[&str] = &[
    "shell",
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "task_history",
    "merge_request",
    "trigger_create",
];
const GROUP_MERGER_TOOLS: &[&str] = &[
    "task_get",
    "task_allowed_operations",
    "task_operation",
    "task_comment",
    "merge_request",
];

pub fn templates() -> &'static [PlatformTemplate] {
    TEMPLATES
}

pub fn template(id: &str) -> Option<&'static PlatformTemplate> {
    TEMPLATES.iter().find(|template| template.id == id)
}

/// Roles that run no LLM node: deterministic stages and the per-project Task Dispatcher.
///
/// They have to start when the operator has not configured a model key yet, otherwise a
/// new project cannot reach assessment and open the human clarification Issue.
///
/// The list lives next to [`TEMPLATES`] because a role exists here only as a template -
/// the dispatcher is the one role this binary creates itself (`ensure_project_dispatcher`).
/// A name no template declares belongs to a capability that was removed: on start,
/// `reconcile_platform_agent_definitions` disables such a definition, so it can never need
/// a model. Keeping the list in the supervisor let it name eight roles that no template
/// had declared any more, and nothing failed when a role was renamed.
const ROLES_WITHOUT_MODEL: &[&str] = &[
    DISPATCHER_ROLE,
    "code_develop:merge_request_creator",
    "code_develop:tester",
    "code_develop:merger",
    "code_develop:finalizer",
    "integration_test:finalizer",
    "code_summary_group:merger",
    "design_consistency_maintenance:scanner",
    "design_iteration:dispatcher",
    "design_iteration:verifier",
    "architecture_design_iteration:dispatcher",
    "architecture_design_iteration:verifier",
    "detailed_design_iteration:dispatcher",
    "detailed_design_iteration:verifier",
    "development_iteration:dispatcher",
    "development_iteration:verifier",
    "interaction_design_iteration:dispatcher",
    "interaction_design_iteration:verifier",
    "visual_design_iteration:dispatcher",
    "visual_design_iteration:verifier",
    "requirements_iteration:dispatcher",
    "requirements_iteration:verifier",
    "test_iteration:dispatcher",
    "test_iteration:verifier",
    "requirement_design:finalizer",
    "requirement_design:merge_request_creator",
    "release:release_manager",
    "release:verifier",
    "release:deployer",
    "release:observer",
];

/// Whether an agent started for `role` needs a model API key.
pub fn role_needs_model(role: &str) -> bool {
    !ROLES_WITHOUT_MODEL.contains(&role)
}

pub async fn ensure_project_agents(
    store: Arc<PostgresStore>,
    supervisor: Arc<AgentSupervisor>,
    base_url: Option<String>,
    model: Option<String>,
    has_api_key: bool,
) {
    loop {
        match AccountRepository::list(store.as_ref(), AccountFilter::default()).await {
            Ok(accounts) if !accounts.is_empty() => break,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(error = %error, "cannot list accounts for platform agents")
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let base_url = base_url.unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
    let model = model.unwrap_or_else(|| "qwen2.5-coder".to_string());
    match ProjectRepository::list(store.as_ref(), ProjectFilter::default()).await {
        Ok(projects) => {
            for project in projects {
                if let Err(error) = ensure_project_dispatcher(
                    store.as_ref(),
                    &supervisor,
                    project.id,
                    &base_url,
                    &model,
                )
                .await
                {
                    tracing::warn!(
                        project = %project.name,
                        %error,
                        "cannot provision project Task Dispatcher"
                    );
                }
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "cannot list projects for Task Dispatcher provisioning")
        }
    }

    reconcile_platform_agent_definitions(store.as_ref(), &supervisor, &base_url, &model).await;

    if !has_api_key {
        tracing::warn!(
            "model API key is not set in the Foundry config file; \
             Task Dispatchers are registered but stopped"
        );
        return;
    }
    supervisor.auto_start().await;
}

/// Ensure the project has one dispatcher definition and keep it aligned with
/// the code-owned prompt and tool list.
pub async fn ensure_project_dispatcher(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
    project_id: Uuid,
    base_url: &str,
    model_name: &str,
) -> Result<(), String> {
    let existing = store
        .list_project_agent_definitions(project_id)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|definition| definition.role == DISPATCHER_ROLE);
    if let Some(definition) = existing {
        let command = dispatcher_command(
            project_id,
            definition.name.clone(),
            definition.account_handle.clone(),
            base_url,
            model_name,
        );
        store
            .update_agent_definition(definition.id, &command)
            .await
            .map_err(|error| error.to_string())?;
        if let Err(error) = supervisor.start(definition.id).await {
            tracing::warn!(agent = %definition.name, %error, "cannot start project Task Dispatcher");
        }
        return Ok(());
    }

    let suffix = Uuid::now_v7().simple().to_string();
    let name = format!("Task Dispatcher {}", &suffix[suffix.len() - 8..]);
    let account = ensure_agent_account(store, &name).await?;
    let command = dispatcher_command(
        project_id,
        name.clone(),
        account.handle.clone(),
        base_url,
        model_name,
    );
    let definition = store
        .insert_agent_definition(&command, account.id, &name)
        .await
        .map_err(|error| error.to_string())?;
    tracing::info!(
        agent = %definition.name,
        project_id = %project_id,
        "registered project Task Dispatcher"
    );
    if let Err(error) = supervisor.start(definition.id).await {
        tracing::warn!(agent = %definition.name, %error, "cannot start project Task Dispatcher");
    }
    Ok(())
}

/// The role of the per-project Task Dispatcher. It is not a platform template: this
/// binary creates the definition, so it must be skipped by template reconciliation.
const DISPATCHER_ROLE: &str = "dispatcher";

fn dispatcher_command(
    project_id: Uuid,
    name: String,
    account_handle: String,
    base_url: &str,
    model_name: &str,
) -> CreateAgentDefinition {
    CreateAgentDefinition {
        name,
        account_handle,
        role: DISPATCHER_ROLE.to_string(),
        project_id,
        model_base_url: base_url.to_string(),
        model_name: model_name.to_string(),
        api_key_env: "OPENAI_API_KEY".to_string(),
        system_prompt: DISPATCH_SYSTEM_PROMPT.to_string(),
        tools: vec![
            "tasks_ready_list".to_string(),
            "task_get".to_string(),
            "task_allowed_operations".to_string(),
            "task_operation".to_string(),
            "task_start".to_string(),
            "task_comment".to_string(),
            "task_history".to_string(),
            "task_add_link".to_string(),
            "task_remove_link".to_string(),
            "task_assign_agent".to_string(),
            "task_links_list".to_string(),
            "agents_list".to_string(),
            "agent_templates_list".to_string(),
            "agent_create_for_role".to_string(),
        ],
        shell: false,
        skills: Vec::new(),
        enabled: true,
    }
}

/// Keep agents created from platform templates in sync with the code-owned
/// template. Agent definitions are otherwise frozen at creation time, so a
/// prompt or tool-list fix would never reach an existing agent. A running
/// agentd loads its definition once at startup, so changed agents are
/// restarted to pick up the new prompt, tools and skills.
async fn reconcile_platform_agent_definitions(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
    base_url: &str,
    model_name: &str,
) {
    let definitions = match store.list_agent_definitions().await {
        Ok(definitions) => definitions,
        Err(error) => {
            tracing::warn!(error = %error, "cannot list agent definitions for reconciliation");
            return;
        }
    };
    for definition in definitions {
        // The per-project Task Dispatcher is created by this binary (`dispatcher_command`)
        // and has no template on purpose. Reading "no template" as "the capability is
        // gone" disabled every project's dispatcher on each start - and `start` refuses a
        // disabled definition - so no task was ever assigned or started again.
        if definition.role == DISPATCHER_ROLE {
            continue;
        }
        let Some(template) = templates().iter().find(|template| {
            definition.role == template.role
                && (definition.name == template.name
                    || definition.name.starts_with(&format!("{} ", template.name)))
        }) else {
            // Templates are the only source of agent roles (`create_from_template` and
            // the dispatcher's `agent_create_for_role` both go through them), so a
            // definition whose role no template declares belongs to a removed
            // capability - `project-assessor` went away with the assessment stage. It
            // is not managed by this binary any more: no workflow assigns it a role,
            // `list_ready_tasks` never returns it, yet `auto_start` starts every enabled
            // definition, so each affected project kept a running agentd and capsule
            // that could never get work. Retire the definition (the account and its
            // history stay) and stop the process.
            if definition.enabled {
                tracing::info!(
                    agent_id = %definition.id,
                    role = %definition.role,
                    "disabling an agent definition whose role has no platform template"
                );
                if let Err(error) = store
                    .set_agent_definition_enabled(definition.id, false)
                    .await
                {
                    tracing::warn!(
                        agent_id = %definition.id,
                        %error,
                        "cannot disable an agent definition without a template"
                    );
                } else {
                    let _ = supervisor.stop(definition.id).await;
                }
            }
            continue;
        };
        let tools_match = definition
            .tools
            .iter()
            .map(String::as_str)
            .eq(template.tools.iter().copied());
        let skills_match = definition
            .skills
            .iter()
            .map(String::as_str)
            .eq(template.skills.iter().copied());
        let shell_match = definition.shell == template.shell;
        if definition.system_prompt == template.system_prompt
            && tools_match
            && skills_match
            && shell_match
        {
            continue;
        }
        let command = CreateAgentDefinition {
            name: definition.name.clone(),
            account_handle: definition.account_handle.clone(),
            role: definition.role.clone(),
            project_id: definition.project_id,
            model_base_url: base_url.to_string(),
            model_name: model_name.to_string(),
            api_key_env: definition.api_key_env.clone(),
            system_prompt: template.system_prompt.to_string(),
            tools: template.tools.iter().map(|tool| tool.to_string()).collect(),
            shell: template.shell,
            skills: template
                .skills
                .iter()
                .map(|skill| skill.to_string())
                .collect(),
            enabled: definition.enabled,
        };
        match store.update_agent_definition(definition.id, &command).await {
            Ok(()) => {
                tracing::info!(
                    agent = %definition.name,
                    role = %definition.role,
                    "reconciled platform agent definition from template"
                );
                if definition.enabled
                    && let Err(error) = supervisor.restart(definition.id).await
                {
                    tracing::warn!(
                        agent = %definition.name,
                        error = %error,
                        "cannot restart agent after definition reconciliation"
                    );
                }
            }
            Err(error) => tracing::warn!(
                agent = %definition.name,
                error = %error,
                "cannot reconcile platform agent definition"
            ),
        }
    }
}

async fn ensure_agent_account(
    store: &PostgresStore,
    display_name: &str,
) -> Result<Account, String> {
    let suffix = Uuid::now_v7().simple().to_string();
    let handle = format!("pm-agent-{}", &suffix[suffix.len() - 8..]);
    let password = new_session_token();
    let hash = hash_password(&password).map_err(|error| error.to_string())?;
    let account = Account::new(
        handle,
        display_name,
        AccountKind::Agent,
        AccountRole::Admin,
        None,
        Some(hash),
    )
    .map_err(|error| error.to_string())?;
    AccountRepository::insert(store, &account)
        .await
        .map_err(|error| error.to_string())?;
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_domain::{RoleKind, TaskWorkflow};

    #[test]
    fn every_agent_role_has_a_platform_template() {
        let roles = TEMPLATES
            .iter()
            .map(|template| template.role)
            .collect::<std::collections::HashSet<_>>();
        let mut missing = Vec::new();
        for workflow in foundry_domain::builtin_workflows() {
            if foundry_domain::is_disabled_workflow(workflow.id()) {
                continue;
            }
            for role in workflow.roles() {
                if role.kind != RoleKind::Agent {
                    continue;
                }
                let key = format!("{}:{}", workflow.id(), role.name);
                if !roles.contains(key.as_str()) {
                    missing.push(key);
                }
            }
        }
        missing.sort();
        assert!(missing.is_empty(), "missing agent templates: {missing:?}");
    }

    #[test]
    fn a_role_that_starts_without_a_model_is_a_declared_role() {
        // `role_needs_model` answers a question about a role that exists. A name left here
        // after its template went away is not harmless: it keeps saying "this capability
        // still runs", and it was exactly how eight removed workflow roles stayed in the
        // supervisor's copy of this list. The dispatcher is the only role without a
        // template - `ensure_project_dispatcher` creates it.
        let declared = TEMPLATES
            .iter()
            .map(|template| template.role)
            .collect::<std::collections::HashSet<_>>();
        for role in ROLES_WITHOUT_MODEL {
            assert!(
                *role == DISPATCHER_ROLE || declared.contains(role),
                "{role} starts without a model but no template declares it"
            );
        }
    }

    #[test]
    fn a_role_with_a_model_stage_needs_a_model_key() {
        // The complement: the roles whose workflow has an LLM stage must not be in the list,
        // or an unconfigured deployment would start them and every model call would fail.
        for role in [
            "code_develop:developer",
            "goal_clarification:clarifier",
            "triage:triage",
            "design:designer",
        ] {
            assert!(role_needs_model(role), "{role} needs a model");
        }
        assert!(!role_needs_model("code_develop:tester"));
        assert!(!role_needs_model(DISPATCHER_ROLE));
    }

    #[test]
    fn design_style_reviewers_load_the_style_skill() {
        for id in [
            "code-summary-style-reviewer",
            "design-consistency-style-reviewer",
        ] {
            let template = template(id).unwrap_or_else(|| panic!("missing template {id}"));
            assert!(
                template.skills.contains(&"style-review"),
                "{id} must load style-review"
            );
            assert!(
                !template.skills.contains(&"design-writing"),
                "{id} must not load the content writing guide"
            );
        }
    }

    #[test]
    fn every_declared_skill_is_a_code_owned_skill() {
        // `agent_definitions.skills` holds IDs, and `compose_system_prompt` fails the run
        // for an ID the code-owned catalog does not know ("a configured skill must never be
        // silently dropped"). Nothing checked the IDs when they were written or reconciled,
        // so a renamed prompt file made every agent that carries it fail on its first run,
        // while the stored definition looked fine. The catalog is the only source of IDs.
        for template in TEMPLATES {
            for id in template.skills {
                assert!(
                    foundry_agent_runtime::skill(id).is_some(),
                    "{} declares unknown skill {id}",
                    template.id
                );
            }
        }
    }

    #[test]
    fn a_template_that_does_not_ask_for_the_shell_does_not_declare_it() {
        // agentd registers the shell tools only for a definition whose `shell` is true, and
        // `reconcile_platform_agent_definitions` writes this list back into
        // `agent_definitions.tools` on every start: a `"shell"` entry under `shell: false`
        // is dropped by the process while the stored definition keeps advertising the
        // capability to everything that reads it (the agents page, `agents_list`).
        for template in TEMPLATES {
            if template.shell {
                continue;
            }
            assert!(
                !template.tools.contains(&"shell"),
                "{} is shell: false but declares the shell tool",
                template.id
            );
        }
    }

    #[test]
    fn writer_template_loads_the_writing_guide() {
        let writer = template("project-document-writer").expect("writer template");
        assert_eq!(writer.role, WRITER_ROLE);
        assert!(writer.tools.contains(&"shell"));
        assert!(!writer.tools.contains(&"document"));
        assert!(writer.skills.contains(&"arche"));
        assert!(writer.skills.contains(&"project-document-writing-guide"));
        assert!(writer.skills.contains(&"project-document-writing"));
    }

    #[test]
    fn clarifier_template_only_asks() {
        let clarifier = template("clarifier").expect("clarifier template");
        assert!(clarifier.tools.contains(&"issue_comment"));
        assert!(!clarifier.skills.contains(&"project-document-writing-guide"));
    }

    #[test]
    fn style_reviewer_loads_the_style_review_skill() {
        let reviewer = template("brief-style-reviewer").expect("style reviewer template");
        assert!(reviewer.tools.contains(&"shell"));
        assert!(!reviewer.tools.contains(&"document"));
        assert!(reviewer.skills.contains(&"arche"));
        assert!(reviewer.skills.contains(&"style-review"));
    }

    #[test]
    fn requirements_reviewer_templates_use_graph_prompts() {
        for id in [
            "requirements-definition-reviewer",
            "requirements-content-reviewer",
            "style-reviewer",
        ] {
            let reviewer = template(id).expect("requirements reviewer template");
            assert!(!reviewer.tools.contains(&"document"), "{id}");
            assert!(reviewer.skills.is_empty(), "{id}");
            assert!(reviewer.system_prompt.is_empty(), "{id}");
        }
    }

    #[test]
    fn requirements_mr_creator_has_its_tools() {
        let creator = template("requirements-mr-creator").expect("requirements MR creator");
        assert!(!creator.shell);
        assert!(creator.tools.contains(&"merge_request"));
        assert!(creator.tools.contains(&"task_operation"));
    }

    #[test]
    fn requirements_analyst_has_no_attached_skills() {
        let analyst = template("requirements-analyst").expect("requirements analyst template");
        assert!(analyst.skills.is_empty());
        assert!(!analyst.tools.contains(&"document"));
        assert!(analyst.system_prompt.contains("arche help requirement"));
        assert!(analyst.system_prompt.contains("arche help requirement-xxx"));
        assert!(
            analyst
                .system_prompt
                .contains("arche comment list --subtree --open")
        );
        assert!(analyst.system_prompt.contains("不需要提交"));
        assert!(!analyst.system_prompt.contains("锚点"));
        assert!(!analyst.system_prompt.contains("不使用 document 工具"));
    }

    #[test]
    fn requirements_reviewers_load_the_review_skill() {
        for id in ["requirements-reviewer", "feasibility-reviewer"] {
            let reviewer = template(id).expect("requirements reviewer template");
            assert!(
                reviewer.skills.contains(&"requirements-arche-review"),
                "{id} should load the review skill"
            );
            assert!(!reviewer.tools.contains(&"document"));
            assert!(
                reviewer
                    .system_prompt
                    .contains("全部对象读完后才开始写评论"),
                "{id} should require reading every object before commenting"
            );
        }
    }

    #[test]
    fn content_reviewer_loads_the_content_review_skill() {
        let reviewer = template("brief-content-reviewer").expect("content reviewer template");
        assert!(reviewer.tools.contains(&"shell"));
        assert!(reviewer.tools.contains(&"merge_request"));
        assert!(!reviewer.tools.contains(&"document"));
        assert!(reviewer.skills.contains(&"arche"));
        assert!(reviewer.skills.contains(&"project-document-writing-guide"));
        assert!(reviewer.skills.contains(&"project-document-content-review"));
    }

    #[test]
    fn development_and_test_templates_load_their_skills() {
        for (id, role, skill) in [
            ("implementer", "iteration:implementer", "development-record"),
            (
                "development-reviewer",
                "iteration:reviewer",
                "development-review",
            ),
            ("test-executor", "test_execution:executor", "test-execution"),
        ] {
            let template = template(id).expect("development/test template");
            assert_eq!(template.role, role);
            assert!(!template.tools.contains(&"document"));
            assert!(template.skills.contains(&skill));
        }

        let implementer = template("implementer").expect("implementer template");
        assert!(implementer.shell);
        assert!(implementer.tools.contains(&"shell"));
        let reviewer = template("development-reviewer").expect("development reviewer");
        assert!(reviewer.shell);
        assert!(reviewer.tools.contains(&"shell"));
        let executor = template("test-executor").expect("test executor");
        assert!(executor.shell);
        assert!(executor.tools.contains(&"shell"));
        assert!(executor.tools.contains(&"artifact_start"));
        assert!(executor.tools.contains(&"artifact_status"));
        assert!(executor.tools.contains(&"browser"));
        assert!(!executor.tools.contains(&"document"));
    }
}
