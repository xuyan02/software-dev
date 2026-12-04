# foundry-agent-runtime

Foundry 的 Agent 运行时。图执行、模型消息协议、模型 Provider、工具契约和 LLM 工具循环都由 `graph-agent` 提供；Foundry 只保留 Agent 定义、提示词、Foundry 工具和业务集成。

## 结构

```text
AgentRuntime
  ├─ graph-agent Agent/Graph    一次 Run = 一个 LLM 节点
  ├─ ModelGateway               模型调用（graph-agent 定义，OpenAI 兼容 / Scripted）
  ├─ graph-agent ToolRegistry   工具契约和注册表
  └─ ContextBundle              显式上下文，渲染进用户消息
```

`AgentRuntime::run` 把系统提示词和用户消息交给 graph-agent 的 LLM 节点，返回 `RunResult { final_message }`。模型返回工具调用时，由 graph-agent 执行工具并把结果继续送回模型，直到模型给出最终答案。

工具契约由 graph-agent 定义。Foundry 工具实现 `graph_agent::Tool`，直接注册到
`graph_agent::ToolRegistry`；固定图节点和 LLM 节点使用同一套工具。工具成功返回
`ToolOutput`，失败返回带稳定 code 的 `ToolError`。

LLM 节点的提示词全部位于 `prompts/` 下的 Markdown 文件，并由节点模块通过
`include_str!` 引用；不要在 `.rs` 文件中写提示词正文。

## 当前工具面

Agent 定义新增 `shell` 字段。`shell = true` 时，agentd 为该 Agent 创建并持有一个常驻 shell，跨任务复用，进程退出时关闭；`shell = false` 时不创建。

工具是白名单：`services/agentd/src/main.rs` 的 `build_tools` 先无条件注册 `project`，再按
`definition.role == "dispatcher"` 追加 8 个调度工具（`tasks_ready_list` / `agents_list` /
`agent_templates_list` / `agent_create_for_role` / `task_assign_agent` / `task_start` / `task_get` /
`task_bind_actor`），然后逐个匹配 `definition.tools` 里的名字
（`task_get` / `task_allowed_operations` / `task_operation` / `task_comment` / `task_history` /
`task_children` / `task_spawn_children` / `task_create_follow_up` / `task_add_link` /
`task_remove_link` / `task_links_list` / `issue_get` / `issue_comment` / `issue_create` / `issue_list` /
`issue_triage_batch` / `issue_triage_result` / `issue_transition` / `trigger_create` / `trigger_list` /
`*_pool_batch` / `merge_request` / `git_merge_request` / `artifact_start|status|logs|stop` /
`browser` / `desktop_screenshot` / `desktop_input` / `service_start|status|logs|stop`），末位未匹配的名字
被静默忽略；`definition.shell` 为真时再注册 `shell` / `read_file` / `read_image` / `write_file` /
`edit_file`。

- `project` 的动作有 `get`、`members`、`quality_get`、`quality_set`（见
  `crates/agent-runtime/src/foundry_project.rs`），不只 `get`。
- `issue` / `task` / `merge_request` / 池批处理等工具不是「全局禁用」：它们由平台模板
  （`services/control-plane/src/platform_agents.rs` 的 `CLARIFIER_TOOLS`、`WRITER_TOOLS`、
  `REQUIREMENTS_ANALYST_TOOLS` 等）按角色给出，模板 tools 会被 reconcile 写进 agent 定义。
- 没有任何 `workspace_*`、`annotations_*`、`document`、`human_ask` 工具：这些能力已移除（`HumanAskTool`
  与 `workspace` 模块都不再存在），技能、提示词与模板的工具清单里也不要引用它们；工作区里跑命令、读文件
  由 `shell` / `read_file` / `read_image` / `write_file` / `edit_file` 承担。

## CodeSummary

`codesummary` 模块是一个固定图：

```text
prepare
  → select_item (arche status --porcelain --detail)
      → 无 sections → summarize → review_file → apply_file
                                  → review_dir  → apply_dir
      → 有 sections → fix ────────→ review_file / review_dir
      → 没有工作项 → review_all → verify
                           ↳ 不通过 → apply_all → unstage → select_item
  → verify → commit/push
```

- `prepare` 在常驻 shell 里 clone/fetch/checkout、执行 `arche source sync` 生成 Directory/File 对象；待处理项由 `select_item` 从 `arche status --porcelain --detail` 读取；
- 文件/目录总结由 `summarize` LLM 节点通过 `shell` 工具完成：用 `arche create` 创建对象，用 `arche update --json` 写设计字段，不直接返回设计文本；
- 修改由独立的 `fix` LLM 节点完成：Review 不通过时只告诉 `fix` “未通过，请查看评论列表”；`fix` 自己找到当前工作项相关文档的 open 评论，重新核对代码和设计后修改文档或对象。Review 输出的 Section 只用于内部路由，不进入 `fix` 提示词；
- CodeSummary 没有按节点加载不同技能的能力；`arche`、`design-writing`、`code-summary` 作为共享技能提供给所有阶段，当前阶段提示词追加在共享技能之后；
- `review` 节点用 `arche status --porcelain --detail` / `arche diff` / `arche show` 检查 worktree；阻塞问题写成对应对象的 `arche comment add`，JSON 只返回 `passed` 和 `sections` 路由。`apply` 节点通过则 `arche add --file` / `arche add --directory`，不通过则进入 `fix`；进入 `fix` 的提示词只说明未通过并查看评论，不传递 Review 的问题正文；
- `review_all` 用 `arche diff --staged` / `arche status --porcelain --detail` 检查已暂存内容，阻塞问题同样写成评论；它返回多个文件/目录，不直接进入单工作项的 `fix`。不通过时 `apply_all` 用 `arche unstage` 退回问题文件/目录，并把对象列表交给 `select_item`，由 `select_item` 分发到 `fix`；
- `verify` 执行 `arche check`、`arche structure check`，通过后 commit/push；失败则流程失败；
- 关系允许前向引用，最终由 `arche check` 解析。

Agent 定义 `shell = true`：工具白名单是 `project` + `shell`，并且 `definition.shell = true` 时还会注册
`read_file` / `read_image` / `write_file` / `edit_file`（见上面的「当前工具面」）；`codesummary.rs` 给
LLM 节点的工具正是 `project`/`shell`/`read_file`/`write_file`/`edit_file`。技能是 `arche`、
`design-writing`、`code-summary`，组模式（`code_summary_group` 模板）还挂 `design-consistency`，
并额外需要 `merge_request` 工具来创建/刷新 DS MR。CodeSummary graph 由
`code_summary_group:summarizer` 使用。

### 组模式

`code_summary_group` 使用同一套 CodeSummary graph，但任务 input 包含：

```json
{
  "directories": ["src"],
  "files": ["src/a.rs"],
  "target_branch": "design-consistency/<root>",
  "source_git_commit": "<git-sha>"
}
```

组模式只处理 `files` 中的文件，不执行全仓 `source sync`；从集成分支创建组分支，提交后推送组分支，并用 `merge_request` 工具创建或刷新关联当前任务的 DS MR。`design-consistency` 技能描述组审查、自动合入、冲突解决和集成流程。

## 人工交互

没有 checkpoint、暂停和恢复。澄清时 Agent 通过工具在统一 Issue 下发表评论，然后正常结束本轮；人类回复后由 control-plane 触发新的 Run，新 Run 重新读取 Issue 继续。

- Agent 通过 `task_links_list` 找到 Task 上的澄清 Issue。
- Agent 用 `issue_get` 读取讨论，用 `issue_comment` 提问。
- Agent 用 `shell` 调 `arche` 在 `project-document-<task-id>` 分支上读取、导入、提交和推送项目说明书（没有服务端文档草稿 API，也没有 `document` 工具：`WRITER_TOOLS` 只有 `shell` + `task_*` + `issue_get`），审查通过后由文风/内容审查者用 `merge_request` 向 `arche_branch` 提交人类审批。
- Agent 不能批准；审批由人类完成。

## 运行

```bash
cargo test -p foundry-agent-runtime

# 脚本化 demo
cargo run -p foundry-agent-runtime --bin foundry-agent -- demo

# 真实 OpenAI 兼容端点
cargo run -p foundry-agent-runtime --bin foundry-agent -- run \
  --base-url http://127.0.0.1:11434/v1 \
  --model qwen2.5-coder \
  --api-key local-key \
  --message "查看需求文档并指出缺失项"

# 同时接入 Foundry 接口和本地沙箱
FOUNDRY_URL=http://127.0.0.1:8080 \
FOUNDRY_TOKEN=<token> \
FOUNDRY_PROJECT=<uuid> \
FOUNDRY_SANDBOX_ROOT=/path/to/workspace \
cargo run -p foundry-agent-runtime --bin foundry-agent -- run \
  --base-url http://127.0.0.1:11434/v1 --model qwen2.5-coder \
  --api-key local-key --message "分析需求并检查代码"

# 项目澄清
FOUNDRY_URL=http://127.0.0.1:8080 \
FOUNDRY_TOKEN=<token> \
FOUNDRY_PROJECT=<uuid> \
FOUNDRY_TASK=<task-uuid> \
cargo run -p foundry-agent-runtime --bin foundry-agent -- clarify \
  --base-url http://127.0.0.1:11434/v1 --model qwen2.5-coder \
  --api-key local-key --message "帮我澄清这个项目的目标"
```

## 组成

- `AgentRuntime` / `AgentRunRequest` / `RunResult`：一次 Agent 执行。
- `Tool` / `ToolRegistry` / `ToolContext` / `ToolOutput` / `ToolError`：graph-agent
  工具契约，Foundry 通过 `tool` 模块直接转发。
- `ContextBundle`：按 kind/source 引用并渲染进用户消息的上下文。
- `FoundryClient`：需求、项目、Anchor 文档、Issue 等 Foundry HTTP 接口。
- 本地沙箱、评测、提示词、技能。
- `services/agentd`：每个智能体一个常驻进程；执行只写日志，不写运行历史。

## 测试

```bash
cargo test -p foundry-agent-runtime
```

包含工具适配、LLM 工具循环、上下文渲染、工具错误回传、评测、沙箱等测试。
