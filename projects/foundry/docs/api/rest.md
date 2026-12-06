# REST v1（JSON）

> 认证、项目选择与错误码见 [README.md](README.md)；MCP 见 [mcp.md](mcp.md)；人类控制台见 [console.md](console.md)。

## 账户

全部账户管理接口只允许全局 `admin`。`GET /api/v1/accounts/{id}` 允许本人或 admin。

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/v1/accounts` | 列出账户 |
| `POST` | `/api/v1/accounts` | 创建账户 |
| `GET` | `/api/v1/accounts/{id}` | 查看账户 |
| `PATCH` | `/api/v1/accounts/{id}` | 修改显示名、邮箱、角色、状态、密码 |

创建：

```json
{
  "handle": "fixer",
  "display_name": "Fixer",
  "kind": "agent",
  "role": "member",
  "email": null,
  "password": "fixer-password"
}
```

`kind`：`human` / `agent`（默认 `human`）。
`role`：`admin` / `member`（默认 `member`）。
`status`：`active` / `suspended`。

最后一个活跃 admin 不能被降级或停用。账户被停用后，其现有会话立即失效。

## 项目

项目是隔离边界。任何活跃账户都可以创建项目，创建者自动成为 Owner。项目用 UUID 定位；名称可修改且不要求唯一。系统不会自动创建项目或默认项目；首个管理员创建完成后，需要显式创建第一个项目。

| 方法 | 路径 | 权限 |
|---|---|---|
| `GET` | `/api/v1/projects` | 列出当前账户可见的项目 |
| `POST` | `/api/v1/projects` | 任何活跃账户 |
| `GET` | `/api/v1/projects/{id}` | 项目成员或全局 admin，返回项目详情和成员 |
| `PATCH` | `/api/v1/projects/{id}` | Owner 或全局 admin |
| `DELETE` | `/api/v1/projects/{id}` | Owner 或全局 admin；永久删除项目和项目范围内全部数据 |
| `POST` | `/api/v1/projects/{id}/members` | Owner 或全局 admin |
| `PATCH` | `/api/v1/projects/{id}/members/{account_id}` | Owner 或全局 admin |
| `DELETE` | `/api/v1/projects/{id}/members/{account_id}` | Owner 或全局 admin |

创建：

```json
{ "name": "Payments", "description": "支付与退款" }
```

`name` 必填；`description` 可选。创建者成为 Owner。

添加成员：

```json
{ "handle": "fixer", "role": "member" }
```

`role`：`viewer` / `member` / `maintainer` / `owner`。项目必须至少保留一个 Owner。

修改项目：

```json
{ "name": "Payments v2", "description": "…", "status": "archived" }
```

归档项目变为只读：不能新增成员、改角色、处理议题。可以重新设为 `active`。

## Actor

请求体不再接受 `actor`。actor 由会话账户派生：

```json
{ "kind": "human", "id": "<account-id>", "name": "<display-name>" }
{ "kind": "agent", "id": "<account-id>", "role": "<display-name>" }
```

`id` 进入状态历史和事件日志。全局角色和项目角色共同决定权限。

## Issue

Issue 是问题空间：反馈、缺陷、问题、想法、任务请求和事故。它和 Requirement 是两层对象，见 [ADR 0004](../adr/0004-issue-vs-requirement.md)。

### 创建

`POST /api/v1/issues` → `201 Created`

需要项目角色至少 `member`。

```json
{
  "title": "部分退款返回 500",
  "description": "申请 30 元退款时接口报错，用户无法完成退款。",
  "kind": "bug",
  "source": { "kind": "support", "reference": "TICKET-42" },
  "severity": "s2",
  "area": "payments",
  "labels": ["refund"],
  "environment": "production",
  "affected_versions": ["1.4.0"],
  "reproduction": "1. 创建 100 元订单\n2. 申请退款 30 元\n3. 接口返回 500",
  "expected": "退款成功，订单余额为 70 元",
  "actual": "HTTP 500"
}
```

必填：`title`、`description`。

可选 `"pool": "development"`：给定池子时议题直接以 `status = pooled` 创建（跳过 `open`），等待对应
环节的迭代任务领取。池子取值：`architecture_design` / `design` / `detailed_design` /
`development` / `interaction` / `requirements` / `tests` / `visual`。

`kind`：`feedback` / `bug` / `question` / `idea` / `task_request` / `incident`（默认 `feedback`）。
`source.kind`：`internal` / `customer` / `support` / `monitoring` / `analytics` / `incident` / `other`（默认 `internal`）。
`severity`：`s1` / `s2` / `s3` / `s4`。Bug 必填。数字越小越严重：`s1` 最严重，`s4` 最轻。
响应在 `severity` 旁边额外带一个 `severity_label`（如 `"S2 · 严重"`），供控制台和智能体工具直接展示。

### 查询

```http
GET /api/v1/issues?status=open&kind=bug&assignee=fixer&text=退款
GET /api/v1/issues/{id}
```

过滤参数：`status`、`kind`、`source`、`assignee`、`text`（标题和描述的子串）。结果按创建时间倒序，最新在前。所有查询都限定在当前项目。

### 评论

`POST /api/v1/issues/{id}/comments`，需要 `member` 及以上。

```json
{
  "body": "已复现，退款失败率约 5%。",
  "internal": false,
  "expected_version": 1
}
```

`internal: true` 表示内部备注。评论会让 Issue 版本递增。

### 状态转换

`POST /api/v1/issues/{id}/transitions`，需要 `maintainer` 及以上。

```json
{ "to": "closed", "expected_version": 5 }
{ "to": "pooled", "pool": "development", "expected_version": 6 }
```

| 目标状态 | 额外要求 |
|---|---|
| `resolved` / `rejected` | `resolution` 非空 |
| `duplicate` | `duplicate_of` 指向同一项目内的 Issue UUID |
| `pooled` | `pool` 必填（池间移动用 `pooled → pooled`）；离开 `pooled` 时 `pool` 必须为空 |
| `closed` | 只能从 `resolved` 进入，且已有 resolution |

实现见 `crates/domain/src/issue.rs` 的 `IssueStatus::allowed_transitions`：`open → pooled /
in_progress / resolved / rejected / duplicate`、`pooled → pooled / in_progress / open / resolved /
rejected / duplicate`、`in_progress → pooled / resolved / rejected`、`resolved → closed /
in_progress`、`closed / rejected / duplicate → open`。

### 分诊

`POST /api/v1/issues/{id}/triage`，需要 `maintainer` 及以上。

```json
{
  "classification": "code_defect",
  "root_cause": "退款金额没有取整",
  "confidence": "high",
  "decision": "code_develop",
  "notes": "已确认是取整分支漏掉了"
}
```

`classification`：`code_defect` / `design_defect` / `requirement_defect` / `test_defect` /
`not_a_problem` / `duplicate` / `needs_info` / `enhancement` / `incident`；`confidence`：`high` /
`medium` / `low`；`root_cause` 与 `decision` 非空（`crates/domain/src/issue.rs` 的
`IssueTriage::validate`）。

`GET /api/v1/issues/triage-batch` 返回等待分诊的议题批次（Task Dispatcher 与常驻分诊任务用它取活）。

项目角色之外，DemoPolicy 仍然限制智能体：不能关闭、拒绝、判重或重开议题，也不能批准需求。最终处置由人类完成。

## Workflow 定义

流程定义不属于项目。平台定义对所有账户可见；账户定义只对所有者和管理员可见。只有人类账户可以写入；Agent 的写操作返回 `403 workflow_forbidden`。完整语法见 [AST 参考](../domain/workflow-ast.md)。

| 方法 | 路径 | 权限 |
|---|---|---|
| `GET` | `/api/v1/workflows` | 当前账户可见的定义 |
| `POST` | `/api/v1/workflows` | 人类账户 |
| `GET` | `/api/v1/workflows/{id}` | 可见 |
| `PATCH` | `/api/v1/workflows/{id}` | 所有者或平台管理员 |
| `GET` | `/api/v1/workflows/{id}/versions` | 可见 |
| `GET` | `/api/v1/workflows/{id}/versions/{version}` | 可见 |
| `GET` | `/api/v1/workflows/{id}/draft` | 所有者或平台管理员 |
| `POST` | `/api/v1/workflows/{id}/draft` | 所有者或平台管理员；打开或创建草稿 |
| `PUT` | `/api/v1/workflows/{id}/draft` | 所有者或平台管理员 |
| `POST` | `/api/v1/workflows/{id}/validate` | 所有者或平台管理员；无副作用 |
| `POST` | `/api/v1/workflows/{id}/publish` | 所有者或平台管理员 |
| `GET` | `/api/v1/workflows/{id}/layout` | 可见 |
| `PUT` | `/api/v1/workflows/{id}/layout` | 所有者或平台管理员 |

创建：

```json
{
  "title": "Payments delivery",
  "scope": "account",
  "copy_from": { "workflow_id": "project", "version": 1 }
}
```

`scope`：`account`（默认）或 `platform`（仅平台管理员）。`copy_from` 可选，引用一个已发布的平台版本；新定义得到新的 id 和独立草稿。响应 `201`：

```json
{ "definition": { "id": "…", "title": "…", "owner": { "kind": "account", "account_id": "…", "display_name": "…" }, "latest_version": null, "draft_revision": 1, "editable": true, "created_at": "…", "updated_at": "…" }, "draft": { "workflow_id": "…", "revision": 1, "body": { … }, "updated_by_account_id": "…", "updated_at": "…" } }
```

保存草稿：

```http
PUT /api/v1/workflows/{id}/draft
If-Match: "<revision>"
Content-Type: application/json
```

```json
{ "body": { "schema_version": 1, "roles": [], "initial_stage": null, "stages": [] }, "client_save_id": "<uuid>" }
```

`If-Match` 必填；缺失返回 `428 precondition_required`，不是单个带引号整数返回 `400 invalid_if_match`。相同 `client_save_id` 重复提交不会重复应用，直接返回当前 revision。响应 `{ "revision": 2, "updated_at": "…" }`。

发布：

```http
POST /api/v1/workflows/{id}/publish
If-Match: "<revision>"
```

发布在同一事务中校验 AST、插入 `version = max(version) + 1`、推进草稿 revision 并写审计事件。响应 `{ "version": 2, "revision": 4, "warnings": [] }`。

校验：

```json
{ "body": { … } }
```

响应 `{ "errors": [{ "path": "stages[0].transitions[0].on", "code": "unknown_stage", "message": "…" }], "warnings": [] }`。

布局：

```json
{ "positions": { "work": { "x": 0, "y": 0 } } }
```

布局不影响版本，last-write-wins；删除 stage 后遗留的坐标会被忽略。

流程错误码：

| HTTP | code | 含义 |
|---|---|---|
| 403 | `workflow_forbidden` | Agent 写操作，或无权编辑/发布该定义 |
| 404 | `workflow_not_found` | 定义不存在或对当前账户不可见 |
| 409 | `workflow_unpublished` | 引用的流程没有已发布版本 |
| 409 | `draft_conflict` | `If-Match` 与当前 revision 不一致；详情含 `current_revision`、`current_updated_at` |
| 409 | `draft_not_found` | 保存/发布时草稿不存在，需要先打开草稿 |
| 413 | `workflow_too_large` | 序列化 AST 超过 1 MiB |
| 422 | `workflow_invalid` | 发布校验失败；详情含 `errors` 和 `warnings` |
| 428 | `precondition_required` | 缺少 `If-Match` |
| 400 | `invalid_if_match` | `If-Match` 不是带引号的 revision |

## 需求与技术设计

需求和技术的唯一权威载体是设计空间中的 Arche 对象，不再提供数据库文档接口或 `document`
工具。需求使用 `requirement` 空间中的 `RequirementUser`、`RequirementStory`、
`RequirementSystem`、`RequirementModule` 和 `RequirementFunction`，领域概念使用
`concept/requirement`。交互设计使用独立的 interaction 空间。技术设计使用现有的技术对象
（系统、模块、命名空间、目录、文件、类型和函数等）。

需求分析和设计任务在独立分支工作，通过设计空间合并请求提交人类审批：

```text
GET  /api/v1/projects/{project}/merge-requests
POST /api/v1/projects/{project}/merge-requests
POST /api/v1/projects/{project}/merge-requests/{id}/approve
POST /api/v1/projects/{project}/merge-requests/{id}/merge
```

开发记录、测试计划和测试报告的锚点文档已删除；证据写入任务评论。

## 技术设计一致性任务

| 方法 | 路径 | 说明 |
|---|---|---|
| `POST` | `/api/v1/tasks/{id}/children` | 创建子任务，携带 input，可串行依赖 |
| `POST` | `/api/v1/tasks/{id}/retry` | 重试进入可重试失败阶段的任务 |
| `POST` | `/api/v1/tasks/{id}/abandon` | 放弃可重试失败阶段的任务 |
| `POST` | `/api/v1/tasks/{id}/actors` | 把真人绑定到 human 任务角色 |
| `POST` | `/api/v1/tasks/{id}/merge-requests` | 为已存在任务创建或刷新 DS MR |
| `GET` | `/api/v1/tasks/{id}/merge-request` | 读取任务关联的 DS MR 摘要（不含完整 changes） |
| `POST` | `/api/v1/projects/{project}/arche/branches/delete` | 删除设计空间分支 |

创建子任务：

```json
{
  "sequential": true,
  "tasks": [
    {
      "workflow": "code_summary_group",
      "title": "Group 1",
      "input": {
        "files": ["src/a.rs"],
        "target_branch": "design-consistency/<root-task>",
        "source_branch": "design-consistency/<root-task>/g1",
        "source_git_commit": "<git-sha>"
      }
    }
  ]
}
```

`retry` 和 `abandon` 只允许项目 Maintainer/Owner 或全局管理员调用。`actors` 允许 Maintainer/Owner、全局管理员或项目 Agent 调用；Task Dispatcher 用它绑定人类角色。

## Arche 合并请求

合并请求保存源/目标分支、创建时的 commit 和合并结果；审批状态从关联 Task 派生，但**审批本身走合并请求的 `/approve` 接口**（见下节的说明），评论走 `/api/v1/tasks/{task}/comments`，只有 `review_rejected`/`close` 这类拒绝动作才走通用 Task operation。合并成功后平台自动删除源分支（受保护分支除外）；再次删除已删除的分支是幂等操作。

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/v1/projects/{project}/merge-requests` | 列出合并请求及其审核 Task |
| `POST` | `/api/v1/projects/{project}/merge-requests` | 创建合并请求并创建审核 Task |
| `GET` | `/api/v1/projects/{project}/merge-requests/{id}` | 合并请求详情、Task、文档级 Markdown 差异和对象差异 |
| `POST` | `/api/v1/projects/{project}/merge-requests/{id}/approve` | 记录人类审批（写入被批准内容的 digest），并把审核 Task 推进到批准后的阶段 |
| `POST` | `/api/v1/projects/{project}/merge-requests/{id}/merge` | 审核通过后执行快进合并；受保护目标分支要求先经 `/approve` |

创建：

```json
{
  "title": "Land feature branch",
  "description": "Move the Arche repository forward",
  "source_branch": "feature",
  "target_branch": "main"
}
```

创建要求源分支包含目标分支（可快进），否则返回 `422 validation_failed`。审批必须走合并请求的
`/approve` 接口：

```http
POST /api/v1/projects/{project}/merge-requests/{id}/approve
{"expected_version": 3}
```

它会记录审批人与被批准内容的 digest，并自行把审核 Task 绑定到 `acceptor` 角色后发送
`review:review_approved`。**不要**用通用 Task operation 接口发送 `review:review_approved` /
`approved`：当任务已有关联合并请求且处于 review / human_review 阶段时，通用接口会返回
`400 reserved_operation`，提示改用合并请求的 approve 端点。

`review:review_rejected`、`merge:close` 仍走通用 Task operation。`merge:merge` 不能通过通用 Task
operation 接口发送；通用接口会返回 `reserved_operation`，必须调用合并请求的 `/merge` 接口，确保
分支确实被移动。受保护目标分支（`arche_branch` / `main` / `master`）的合并还要求源分支上设计评论数
为 0 且存在已记录的审批 digest。合并请求状态为 `reviewing` / `approved` / `merged` / `rejected` /
`closed`，全部由 Task 的 state、stage 和 result 派生，不单独持久化。评论使用
`/api/v1/tasks/{task_id}/comments`。

## Task

Task 属于唯一项目，不能跨项目。`/api/v1/tasks/{id}` 及其操作、评论、历史和链接接口只按 `task_id` 解析所属项目，并校验当前账户对该项目可见；这些接口不使用 `X-Foundry-Project`。

任务操作使用 `stage:operation` 形式，例如 `human_review:approved`、`writing:completed`。引擎解析阶段名并校验它是否等于任务当前阶段；阶段不一致的操作会被丢弃。`allowed-operations` 返回的已经是带阶段前缀的操作名。

## Task 链接

Task 可以附加指向 Issue、需求文档、设计文档、ADR、契约、决策、其他 Task、Artifact 或外部 URL 的链接。

```text
GET    /api/v1/tasks/{id}/links
POST   /api/v1/tasks/{id}/links
DELETE /api/v1/tasks/{id}/links/{link_id}
```

请求体：

```json
{
  "kind": "url",
  "url": "https://example.com/refund-spec",
  "title": "退款规范",
  "relation": "references",
  "metadata": {}
}
```

内部对象使用 `target_id`：

```json
{
  "kind": "issue",
  "target_id": "<issue-uuid>",
  "title": "项目澄清",
  "relation": "clarifies"
}
```

规则：`kind=url` 必须有 `url`；其他 kind 必须有 `target_id`；同一 Task 下相同 `(kind, relation, target/url)` 去重。
