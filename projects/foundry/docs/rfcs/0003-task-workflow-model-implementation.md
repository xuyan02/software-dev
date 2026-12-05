# RFC 0003 附录：数据模型、接口、迁移与实施计划

本文件承接[《RFC 0003：Task 工作流模型》](0003-task-workflow-model.md)的 §11–§16：持久化 schema 与对象模型、REST/MCP/CLI/Web 契约、与实现的关系、实施计划、验收标准与风险。任务状态机、阶段语义与运行时规则留在主文档，节号保持不变。

## 11. 数据模型与对象模型

### 11.1 数据库模型

| 表 | 用途 |
|---|---|
| `tasks` | 新 Task 聚合快照 |
| `task_dependencies` | Task 创建时固定的依赖关系 |
| `task_actors` | Task 的 role 成员、active actor 和每个 actor 的 `work` |
| `task_comments` | Task 评论，人类/智能体交流与附加信息 |
| `task_inputs` | 输入信号、幂等键、授权结果 |
| `requirements` | 需求池当前版本 |
| `requirement_revisions` | Requirement 版本历史 |
| `documents` / `document_links` | 附件元数据及关联 |
| `project_workflow_configs` | 项目流程/验收配置版本 |
| `events` | 现有事件表，增加 Task/流程关联字段；`Task.operations` 的数据源 |
| `projects` | 增加 `root_task_id`、`active_config_version`、`project_manager_account_id` |

平台事件总线另建 `event_consumer_cursors(consumer_id, partition_key, last_seq)`（[RFC 0004](0004-durable-event-bus.md)），不属于 Task 数据模型；Task 不建自己的游标表或通知表。

`tasks` 关键字段：

```sql
id uuid primary key
project_id uuid not null
parent_id uuid null
workflow text not null
title text not null
state text not null
stage text null
result text null
created_at timestamptz not null
updated_at timestamptz not null
completed_at timestamptz null
```

`task_dependencies`：

```sql
task_id uuid not null references tasks(id)
depends_on_task_id uuid not null references tasks(id)
primary key (task_id, depends_on_task_id)
check (task_id <> depends_on_task_id)
```

`task_actors`：

```sql
task_id uuid not null
role_key text not null
account_id uuid not null
active boolean not null default false
work text null
primary key (task_id, role_key, account_id)
```

`task_comments`：

```sql
id uuid primary key
task_id uuid not null
author_account_id uuid not null
body text not null
created_at timestamptz not null
```

约束：

- `task_actors` 对 `(task_id, role_key, account_id)` 唯一。
- `task_actors` 建索引 `(task_id, active)` 用于读取当前 active actors，建索引 `(account_id, task_id)` 用于“我的 Task”查询。
- `task_dependencies` 对 `(task_id, depends_on_task_id)` 唯一；主键覆盖按 `task_id` 读取依赖和 `dispatch_state` 计算。
- 依赖只能引用同一项目、创建时已存在的 Task，不能是自身祖先；由应用层在创建事务中校验。`task_id <> depends_on_task_id` 由数据库约束兜底。
- 依赖只在 Task 创建时写入，没有更新或删除依赖的 API/effect；因此不需要环检测表或递归查询。要改变依赖，创建新 Task，旧 Task 保留。

调度状态不建列、不建表，由 `tasks.state` 和 `task_dependencies` 派生。待调度查询：

```sql
select t.*
from tasks t
where t.state = 'pending'
  and not exists (
    select 1
    from task_dependencies d
    join tasks dep on dep.id = d.depends_on_task_id
    where d.task_id = t.id
      and dep.state <> 'completed'
  );
```

- 为调度查询建 `tasks(state)` 部分索引（`where state = 'pending'`）；`task_dependencies` 主键覆盖按 `task_id` 查依赖。
- `dispatch_state` 不写入 `tasks`，不进入 `events`，也不新建调度队列表。调度器查询 `Ready`；需要认领/租约时另建 claim/lease，不复用 `state`。

- `task_comments` 建索引 `(task_id, created_at, id)`，用于按时间读取评论。
- 评论是追加式内容；首期不更新、不删除。`body` 非空由应用层校验，author 从会话派生。
- `task_inputs` 对 `(task_id, idempotency_key)` 唯一。
- Task 操作历史不新建表；从 `events` 按 `aggregate_id = task_id` 读取，按 `seq` 倒序。已接受的输入和每个流程效果必须与状态变更、consumer 游标推进在同一事务写入。
- 依赖完成不写跨 Task 事件；依赖方是否可调度由 `tasks.state` 和 `task_dependencies` 派生，读取时计算。
- 调度器查询 `dispatch_state = ready` 后，向 Task 的事件流追加 `DispatchRequested`；该事件只唤醒 workflow，不修改 `state`。`DispatchRequested` 可以重复提交，workflow 必须幂等。
- 依赖永远不会完成时依赖方保持 `Blocked`；PM 的等待池查询 `Blocked` Task 及其依赖状态，发现长期不满足的依赖时升级。
- 依赖门禁由命令处理器在应用 `SetState(Pending → InProgress)` 和 `Complete` 时校验，不依赖 workflow 自觉；未全部 `Completed` 时 Task 只能保持 `Pending`。
- 所有 Task 状态、角色成员和 active actor 修改都走 `task-workflow` consumer；`process_partition` 先锁 consumer 游标，再锁 Task 行。不使用版本字段；评论是独立追加，不在此列。
- Task 终止后 `state`/`stage`/`result` 不可变；终止时 `task_actors.active` 全部置为 `false`。
- 父 Task 的 `Complete` 在同一个 Task 行锁内校验所有直接子 Task 都为 `Completed`；没有终止级联，也没有跨 Task 的批量锁。
- 附件内容按 ADR 0003 存 Git/对象存储，Postgres 存 URI、hash、类型、版本。
- 流程定义首期在代码注册表中，不建数据库表；Task 只存 `workflow`（workflow id）。

### 11.2 对象模型

持久化对象统一使用 `DAO` 后缀，只映射数据库列；视图对象使用领域名称，可以组合 DAO 数据、workflow 定义和 actor 相关派生数据，但不写回数据库。仓库的读写接口只使用 DAO；应用层对外返回视图对象。

持久化对象：

```rust
pub struct TaskDAO {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub parent_id: Option<TaskId>,
    pub workflow: WorkflowId,
    pub title: String,
    pub state: TaskState,
    pub stage: Option<StageKey>,
    pub result: Option<TaskResult>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

pub struct TaskDependencyDAO {
    pub task_id: TaskId,
    pub depends_on_task_id: TaskId,
}

pub struct TaskActorDAO {
    pub task_id: TaskId,
    pub role_key: RoleKey,
    pub account_id: AccountId,
    pub active: bool,
    pub work: Option<String>,
}

pub struct TaskCommentDAO {
    pub id: CommentId,
    pub task_id: TaskId,
    pub author_account_id: AccountId,
    pub body: String,
    pub created_at: Timestamp,
}
```

视图对象：

```rust
pub enum TaskDispatchState {
    Blocked,
    Ready,
    Running,
    Closed,
}

pub struct Task {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub parent_id: Option<TaskId>,
    pub workflow: WorkflowId,
    pub title: String,
    pub state: TaskState,
    pub dispatch_state: TaskDispatchState,
    pub stage: Option<StageKey>,
    pub result: Option<TaskResult>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub dependencies: Vec<TaskDependency>,
    pub role_specs: Vec<RoleSpec>,
    pub actors: Vec<TaskActor>,
    // 已由 `allowed_operations: Vec<OperationKey>` 取代（RFC 0006 §3.2）。
    pub allowed_inputs: Vec<SignalKey>,
    pub comments: Vec<TaskComment>,
    pub operations: Vec<TaskOperation>,
}

pub struct TaskDependency {
    pub task_id: TaskId,
    pub title: String,
    pub state: TaskState,
    pub result: Option<TaskResult>,
}

pub struct TaskActor {
    pub role_key: RoleKey,
    pub account_id: AccountId,
    pub display_name: String,
    pub active: bool,
    pub work: Option<String>,
}

pub struct TaskComment {
    pub id: CommentId,
    pub author_account_id: AccountId,
    pub author_display_name: String,
    pub author_kind: AccountKind,
    pub body: String,
    pub created_at: Timestamp,
}

pub struct TaskOperation {
    pub id: EventId,
    pub kind: DomainEventKind,
    pub actor: Actor,
    pub occurred_at: Timestamp,
    pub payload: serde_json::Value,
}
```

规则：

1. `TaskDAO`、`TaskDependencyDAO`、`TaskActorDAO` 和 `TaskCommentDAO` 是持久化对象；只有它们能被仓库写入。
2. `Task`、`TaskDependency`、`TaskActor`、`TaskComment` 和 `TaskOperation` 是视图对象，由每次读取时的 DAO/事件数据和视图数据构造，不是数据库行的别名。`Task.role_specs` 来自 workflow 注册表，`Task.allowed_inputs` 来自 workflow 的 stage 声明并经授权过滤，二者都不是数据库列。`SignalKey` 是 workflow 注册的信号标识（如 `completed`、`approved`），也不是数据库列。
3. `Task.actors` 是 `task_actors` 的视图投影，额外带上 `display_name`。可见范围按 viewer 裁剪：PM/Owner 看到全部角色成员；普通 viewer 看到所有 `active = true` 的行以及自己的行；其他 inactive 行不进入视图。`display_name` 只用于展示，不参与流程判断。
4. `work` 是隔离字段：只有 viewer 自己的 active 行，或 PM/Owner 查看时，`TaskActor.work` 才为 `Some`；其他 actor 的行一律为 `None`。构造 `Task` 时必须执行该裁剪，不能依赖调用方自觉。
5. API 返回的 `my_assignments` 和 `active_actors` 是 `Task.actors` 的投影，不是独立字段：前者按 viewer 过滤，后者按 `active = true` 过滤。
6. 视图字段不参与 workflow 决策。workflow 只读取 `TaskDAO`、`TaskActorDAO`、依赖状态和项目配置，不读取 `display_name`、`TaskDependency.title` 等展示数据。
7. 写入路径只接受 DAO；不能把 `Task` / `TaskDependency` / `TaskActor` / `TaskComment` 直接写回数据库。
8. `Task` 是快照；命令执行后重新读取，不跨 viewer 缓存。
9. `Task.operations` 是当前 Task 的只读操作历史，按 `events.seq` 倒序排列（写入顺序；展示时间用 `occurred_at`）；元素来自 `events` 中 `aggregate_id = task.id` 的不可变事件，不写入 `tasks` 表，也不新建操作表。`DomainEventKind` 增加 Task 事件类型，至少覆盖 4.2 的事件和 `state`/`stage`/`result` 变化。
10. 每条已接受的输入、角色成员添加和每个流程效果都必须在同一事务中写一条事件；因此 `Task.operations` 覆盖 Task 创建、输入、`state`/`stage`/`result` 变化、角色成员添加、active actor/`work` 变化、子 Task 创建/终止和调度唤醒。未授权输入只进入安全审计，不进入 `Task.operations`。
11. `TaskOperation.payload` 是事件详情的只读快照，按 `kind` 解释；视图层可以格式化，但不能回写，也不能用于 workflow 决策。
12. `Task.operations` 是分页读取的视图；`GET /tasks/{id}` 只返回最近一页，完整历史用 `/history`；分页游标基于 `events.seq`。
13. `Task.operations` 同样按 viewer 裁剪；事件 payload 中的 `work` 在构造 `TaskOperation` 时移除，只有对应 actor 或 PM/Owner 可见；其他 viewer 只能看到操作类型、actor、时间和其余非敏感字段。历史列表不能成为绕过 `work` 隔离的通道。
14. 列表查询不填充 `Task.dependencies` 完整摘要、`Task.comments` 和 `Task.operations`；但会计算 `Task.dispatch_state`（一个 `NOT EXISTS` 判断），因为调度查询需要。只有 Task 详情和对应子资源接口才读取完整依赖、评论和事件日志。
15. 评论、附件和 Requirement 是独立内容对象，不进入 `Task.operations`；评论通过 `Task.comments` 展示，附件和 Requirement 仍按各自对象管理。操作记录只覆盖 Task 生命周期和流程操作。
16. `Task.comments` 是 `task_comments` 的视图投影，按 `created_at` 正序（最早在前），同一时间按 `id`；`author_display_name` 和 `author_kind` 来自 accounts，只用于展示。
17. 评论是追加式内容；首期不支持编辑、删除或回复线程。创建评论由有权访问该 Task 且具备评论权限的项目成员发起，author 从会话派生，请求体不能指定 author。评论写入是独立追加操作，不进入 workflow 命令路径，也不需要 Task 行锁。Task 终止后仍可追加评论，评论不影响终止状态的不可变性。
18. 评论不驱动流程：不改变 `state`/`stage`/`result`/active actors/`work`，也不进入 `Task.operations`；需要流程响应的内容必须另发输入信号。
19. 评论对所有有权查看该 Task 的项目成员可见；首期不设 internal 标记，也不做 `work` 式隔离。
20. `GET /tasks/{id}` 返回最近一页评论（页内按 `created_at, id` 正序）；完整列表通过 `GET /tasks/{id}/comments` 分页读取。
21. `Task.dependencies` 是 `task_dependencies` 的视图投影，按 `depends_on_task_id` 稳定排序；`TaskDependency` 的 `title`、`state`、`result` 来自依赖 Task 的当前快照，只用于展示和判断依赖是否完成。不单独存储 `satisfied`，它等价于 `state == Completed`。
22. 依赖只能通过 `TaskDependencyDAO` 在 Task 创建事务中写入；`tasks` 表没有 `dependencies` 列，视图不能写回。创建后没有修改依赖的 API 或 workflow effect。
23. `TaskCreated` 事件 payload 包含创建时的依赖列表；依赖创建后不可变，因此 `Task.operations` 不需要依赖变更事件。依赖完成不写入依赖方的事件；依赖方被调度器唤醒时写入 `DispatchRequested`，actor 为 `System`，payload 不含依赖结果，workflow 直接读取当前 `DependencyState`。
24. workflow 收到的是 `DependencyState`（`task_id`、`state`、`result`），不是 `TaskDependency` 视图；脚本不能用依赖的标题或展示字段做流程判断。
25. 依赖摘要与依赖 Task 的可见性一致，按项目隔离；首期同一项目成员都可以看到。依赖不引入新的 `work` 式隔离。
26. `Task.dispatch_state` 是只读派生字段，不是 `TaskDAO` 列，不建表；由 `state` 和依赖状态按 3.2 的规则计算。
27. `Blocked`/`Ready` 只用于 `state = Pending`；`Running` 对应 `InProgress`；`Closed` 对应 `Completed`。无依赖或依赖全部 `Completed` 的 Pending Task 是 `Ready`；任一依赖不是 `Completed` 是 `Blocked`。
28. `dispatch_state` 每次读取时计算，不写回、不进入 `Task.operations`，也不作为 workflow 决策输入；workflow 使用 `TaskState` 和 `DependencyState`。
29. 列表查询可以计算 `Task.dispatch_state`（一个 `NOT EXISTS` 判断），但不填充完整 `Task.dependencies` 摘要；详情同时返回两者。
30. 不新增 `TaskDispatchState` 表/列，也不新增 `TaskReady` 事件；调度器直接查询 `GET /tasks?dispatch_state=ready`，发现后向事件流追加 `DispatchRequested`。

## 12. API、MCP、CLI、Web

### 12.1 REST

| 方法 | 路径 | 说明 |
|---|---|---|
| `POST` | `/api/v1/projects` | 创建项目，同时创建 Root Task |
| `GET` | `/api/v1/tasks` | 按项目、`state`、`dispatch_state`、`stage`、role、active actor、parent 过滤 |
| `GET` | `/api/v1/tasks/{id}` | Task、`dispatch_state`、依赖摘要、角色成员、active actors、当前 actor 的 `work`、允许的输入、最近一页评论、最近一页操作记录、子 Task 摘要 |
| `POST` | `/api/v1/tasks/{id}/operations` | 发送操作（旧 `/inputs` + `signal`，见 RFC 0006 §10） |
| `GET` | `/api/v1/tasks/{id}/allowed-operations` | 当前 actor 可发送的操作（旧 `allowed-inputs`） |
| `GET` | `/api/v1/tasks/{id}/comments` | 分页读取评论 |
| `POST` | `/api/v1/tasks/{id}/comments` | 添加评论 |
| `PUT` | `/api/v1/tasks/{id}/roles/{role}/actors/{account_id}` | PM 加入角色成员（仅 PM） |
| `GET` | `/api/v1/tasks/{id}/history` | 分页操作历史（`TaskOperation`） |
| `POST` | `/api/v1/tasks/{id}/attachments` | 登记附件元数据 |
| `GET` | `/api/v1/projects/{id}/requirements` | 需求池 |
| `POST` | `/api/v1/projects/{id}/requirements` | 创建粗略需求 |
| `PATCH` | `/api/v1/requirements/{id}` | 需求分析更新/新版本 |
| `GET` | `/api/v1/projects/{id}/workflow-config` | 当前配置 |
| `PUT` | `/api/v1/projects/{id}/workflow-config` | 创建新配置版本（按策略审批） |

`GET /tasks?dispatch_state=ready` 是调度器和 PM 的待调度查询；`dispatch_state=blocked` 用于查看等待依赖的 Task。该过滤由 `state` 和 `task_dependencies` 派生，不新增数据库列。

输入请求：

```json
{
  "signal": "completed",
  "idempotency_key": "task-...:completed:1"
}
```

评论请求：

```json
{
  "body": "已复现，建议先检查..."
}
```

Task 详情返回当前 actor 自己的 assignment；其他 active actor 只显示角色和身份，不暴露 `work`。`my_assignments` 和 `active_actors` 都是 `Task.actors` 的投影，不是独立存储的数据：

```json
{
  "id": "t1",
  "state": "InProgress",
  "stage": "review",
  "dispatch_state": "running",
  "dependencies": [
    {
      "task_id": "...",
      "title": "完成数据模型",
      "state": "Completed",
      "result": "approved"
    },
    {
      "task_id": "...",
      "title": "实现 API",
      "state": "Completed",
      "result": "approved"
    }
  ],
  "my_assignments": [
    { "role": "reviewer", "work": "审查安全性", "active": true }
  ],
  "active_actors": [
    { "role": "reviewer", "account_id": "...", "display_name": "Alice" },
    { "role": "reviewer", "account_id": "...", "display_name": "Bob" }
  ],
  "allowed_inputs": ["approve", "reject"],
  "comments": [
    {
      "id": "...",
      "author_account_id": "...",
      "author_display_name": "Alice",
      "author_kind": "human",
      "body": "已复现，建议先检查...",
      "created_at": "2026-11-04T..."
    }
  ]
}
```

不提供外部直接创建任意 Task 的接口。Root Task 由项目创建生成；子 Task 由流程脚本创建；人类/智能体通过 Requirements 和输入信号参与。

不提供外部修改依赖的接口。依赖只由创建 Task 的父流程在创建时指定；需要改变依赖时，创建新 Task，旧 Task 保留。

### 12.2 MCP 工具

- `list_tasks` / `get_task` / `list_task_children`
- `send_task_input`
- `list_task_comments` / `add_task_comment`
- `list_task_roles` / `add_task_role_actor` / `remove_task_role_actor`
- `list_allowed_inputs`
- `get_task_history`
- `list_requirements` / `create_requirement` / `update_requirement`
- `attach_document`
- `get_workflow_config` / `update_workflow_config`

`get_task` 返回 `dispatch_state`、依赖摘要、最近一页评论和操作记录；`list_tasks` 支持 `dispatch_state` 过滤（如 `ready`、`blocked`）；`list_task_comments` 分页读取评论；`get_task_history` 分页读取完整历史。没有新增或修改依赖的 MCP 工具。

工具只操作当前项目；权限由会话、项目上下文、角色成员、active actors 和配置共同决定。

### 12.3 CLI

```bash
foundry task list
foundry task list --dispatch ready
foundry task get <ID>
foundry task input <ID> --signal completed
foundry task comments <ID>
foundry task comment add <ID> --body "已复现，建议先检查..."
foundry task roles <ID>
foundry task role add <ID> --role acceptor --account <ACCOUNT>
foundry task role remove <ID> --role acceptor --account <ACCOUNT>
foundry task history <ID>
foundry requirement list
foundry requirement create fixtures/requirements/partial-refund.json
foundry requirement update <ID> fixtures/requirements/partial-refund-analyzed.json
foundry project config get
```

`task get` 返回 `dispatch_state` 和依赖摘要；`task list --dispatch ready` 查询待调度 Task。没有新增或修改依赖的命令，依赖由父流程在创建 Task 时指定。

### 12.4 Web

- 项目页：Root Task、当前 stage、子 Task 树、需求池。
- 我的 Task：我是 active actor 的 Task，按 stage 分组。
- 待调度：`dispatch_state = Ready` 的 Task；`Blocked` 的 Task 单独展示阻塞依赖。
- Task 详情：`state`/`dispatch_state`/stage、依赖 Task 列表与状态、角色成员、active actors、我的 `work`、允许的输入按钮、最近一页操作记录、评论列表与评论输入框、附件、子 Task。
- PM 视图：缺少角色成员的 role、`Ready` 待调度池、`Blocked` 等待池、停滞 Task、升级队列。
- 需求池：raw/analyzed 过滤、添加需求、查看来源和开放问题。
- 配置页：验收点的人类要求、角色约束。

按钮只展示当前 actor 允许的输入；服务端仍独立校验。

### 12.5 错误码

| HTTP | code | 含义 |
|---|---|---|
| 400 | `invalid_signal` | 信号不在当前 stage 允许列表 |
| 400 | `invalid_comment` | 评论内容为空或不可用 |
| 403 | `not_active_actor` | 不是当前 active actor |
| 403 | `policy_denied` | 项目配置/策略拒绝 |
| 403 | `human_acceptance_required` | 该验收点要求人类 |
| 404 | `not_found` | 对象不存在或不属于当前项目 |
| 409 | `invalid_state` | 当前 state/stage 不接受该信号 |
| 409 | `dependencies_unmet` | 依赖未全部 `Completed`，不能开始或完成 |
| 409 | `role_unbound` | 角色没有成员，无法激活 |
| 409 | `role_capacity_exceeded` | 角色成员数超过 `max_actors` |
| 500 | `workflow_error` | 流程脚本执行失败 |
| 503 | `workflow_unavailable` | 流程运行时不可用 |

## 13. 与现有实现的关系

### 13.1 命名冲突

新模型的 Task 取代原 Issue。当前代码中的旧 Task 聚合（Todo / InProgress / Blocked / Review / Done）不进入新模型：

- 新聚合使用 `Task` 名称；
- 旧 Task 重命名/标记为 `LegacyTask` 或删除（实现前检查引用）；
- 原 Issue 的 API 和数据迁移到 Task；
- 新 API 使用 `/tasks`，旧 `/issues` 作为兼容别名或只读过渡。

### 13.2 Issue 迁移

- 为每个已有项目创建 Root Task（`workflow=legacy_project_v1`）。
- 每个 Issue 迁移为 Root 下的子 Task（`workflow=legacy_issue_v1`）。
- 旧状态映射：

| 旧 IssueStatus | 新 state | stage | result |
|---|---|---|---|
| Open | Pending | open | — |
| Triaged | Pending | triaged | — |
| InProgress | InProgress | in_progress | — |
| Resolved | InProgress | resolved | — |
| Closed | Completed | closed | closed |
| Rejected | Completed | rejected | rejected |
| Duplicate | Completed | duplicate | duplicate |

- `legacy_issue_v1` 保留旧转换规则和旧字段；旧 `/issues` 端点映射到 Task 输入。
- 新项目和新任务使用新流程；旧项目可以逐步迁移，不强制一次性切换。

### 13.3 与 RFC 0002 的关系

本 RFC 取代 RFC 0002 中：

- Issue 的 `status`/`stage` 双层模型；
- 旧 Task 聚合；
- 项目流程对象的状态机表达；
- Issue 级权限覆盖中与 Task 流程相关的部分。

RFC 0002 中关于策略版本、审批、证据、发布、外部执行面、安全的原则仍适用，但需要按新 Task 模型重新映射。

## 14. 实施计划

### 阶段 0：确认设计

- 评审本 RFC。
- 确认旧 Task 聚合的处置和 Issue 迁移策略。
- 确认流程定义首期使用 Rust 代码而非 DSL。
- 确认授权粒度的首期范围。

### 阶段 1：平台事件总线

- 按 [RFC 0004](0004-durable-event-bus.md) 实现 `EventLog`、`Subscription`、`EventConsumer`、`UnitOfWork`、consumer 游标和 dispatcher。
- 内存实现覆盖顺序、分区隔离、游标推进和失败回滚。
- Postgres 实现 `event_consumer_cursors`（迁移 `0006_event_consumer_cursors.sql`）、`events(kind, seq)` 索引、`process_partition` 和多实例 `SKIP LOCKED`。
- control-plane 启动 dispatcher；此时还没有 `task-workflow` consumer。

### 阶段 2：领域与内存运行时

- `TaskDAO`、`TaskDependencyDAO`、`TaskActorDAO`、`TaskCommentDAO`、`Task`、`TaskDependency`、`TaskActor`、`TaskComment`、`TaskOperation`、`TaskState`、`TaskDispatchState`、`StageKey`、`TaskResult`、`WorkflowId`、`RoleSpec`、`Requirement`。
- `TaskWorkflow` trait、`WorkflowContext`、`DependencyState`、`Effect`。
- 内存仓库和确定性测试。
- 覆盖需求发现、迭代推演、父子终止事件、拒绝回退、依赖门禁和调度唤醒。

### 阶段 3：持久化与 Task consumer

- `tasks`、`task_dependencies`、`task_actors`、`task_comments`、`task_inputs`、`requirements`、`requirement_revisions`、`documents`。
- 实现 `task-workflow` consumer：按 `task_id` 分区、事务型投递、订阅触发事件。
- 同 Task 命令经 `process_partition` 串行化；幂等输入、效果事件和游标同事务。
- 依赖门禁、调度器查询 `Ready` 并追加 `DispatchRequested`、workflow 幂等处理重复唤醒。
- `dispatch_state` 派生查询和 `tasks(state)` 部分索引；不新增调度列/表。
- `Task.operations` 从 `events` 分页投影，不新建操作表。
- 迁移脚本和旧 Issue 兼容层。

### 阶段 4：PM、配置与授权

- PM 账户/项目管理者能力。
- PM 的 `Ready` 待调度池和 `Blocked` 等待池视图。
- 角色成员 API/MCP/CLI。
- 项目配置版本、人类验收点、角色约束。
- 授权引擎接入（先实现维度，规则粒度可迭代）。

### 阶段 5：默认流程

- `project`、`goal_clarification`、`requirements_discovery`、`requirements_analysis`、`architecture_design`、`roadmap`、`iteration`、`release`、`project_review`。
- Root 创建、子 Task 创建、迭代 just-in-time；发布和项目复盘模板暂不接入 Root。
- Web/MCP/CLI 操作面。

### 阶段 6：迁移与端到端

- 完成路径、失败 `result`、父 Task 子 Task 门禁。
- Issue 数据迁移和旧端点兼容。
- 端到端仿真：项目创建 → 目标澄清 → 需求发现/分析 → 架构 → Roadmap → 迭代 1/2。
- 依赖场景：创建带依赖的子 Task、依赖满足前拒绝启动、依赖完成后由调度器唤醒、依赖永远不完成时的升级路径。
- 调度状态场景：`Blocked` 与 `Ready` 的派生、`dispatch_state=ready` 过滤、`Ready` 不自动启动。
- 事件总线场景：跨 Task 触发只追加事件、目标 workflow 由 dispatcher 执行、重试不产生部分效果、并发命令与 dispatcher 不死锁。
- 审计、指标、异常升级。

## 15. 验收标准

1. 创建项目后自动创建 Root Task，并由 Root 流程创建目标澄清子 Task。
2. 只有 PM 能添加角色成员，不能移除；PM 不能设置 active actor 或 `work`，active actors 由 workflow 设置；项目 Owner 和 Admin 不能代替 PM 绑定角色成员。
3. 需求发现 Task 支持 `discoverer`/`acceptor` 角色；`approved` 完成，`rejected` 退回同一 Task，不创建新 Task。
4. 需求池包含 Requirement，不包含 Task；流程脚本不读取 Requirement 内容。
5. 迭代 Task 支持 planner → implementer → reviewer → acceptor 的 stage/active actor 切换；`changes_requested` 和 `rejected` 能退回；上一迭代终止后才创建下一迭代。
6. 首期 Root 默认流程不包含独立发布和主动项目完成；Root 没有 `release_requested`、`project_complete_requested`、`retry`、`cancel` 输入，只按子 Task 终止事件推进。
7. 父 Task 只根据子 Task 的 `result` 分支；没有“所有子 Task 完成就自动完成父 Task”的规则，但父 Task 的 `Complete` 要求所有直接子 Task 已 `Completed`。
8. 任何流程脚本都不能修改其他 Task 的 `state`/`stage`/active actors/`work`；跨 Task 只能向目标事件流追加触发事件。
9. 输入信号是纯信号；附件和 Requirement 内容不进入信号。
10. 人类验收点由项目配置决定；配置变化不回溯已进入的验收。
11. 首期没有取消：没有 `cancel` 输入、`CancelRequested` 事件、`cancelling` stage 或 `Cancelled` 状态；Task 只能通过 `Complete` 结束。
12. 所有状态、stage、active actor、work、角色成员、输入、配置变更可审计。
13. 旧 Issue 数据迁移后仍可按 legacy workflow 读取/处理。
14. Web、REST、MCP、CLI 对同一 Task 和同一输入给出一致结果。
15. 同一 Task 可以同时有多个 active actor；每个 actor 只看到自己的 `work`，其他 actor 只看到活跃参与者和角色。
16. `GET /tasks/{id}` 返回最近一页 `Task.operations`；`/history` 可分页读取完整操作历史；两者都来自不可变 `events`，不新增 Task 列或操作表。
17. 人类/智能体可以给 Task 追加评论；评论按时间展示，author 来自会话；评论不改变 `state`/`stage`，也不进入 `Task.operations`。
18. 有依赖的 Task 在所有依赖 `Completed` 前不能进入 `InProgress` 或 `Completed`；依赖完成后依赖方变为 `Ready`，由调度器发现并唤醒 workflow，系统不自动启动，是否开始由依赖方 workflow 决定。
19. 依赖只能引用同项目、创建时已存在的 Task，不能是自身祖先；依赖创建后不可变，因此不需要环检测。
20. `Pending` 且依赖未全部 `Completed` 的 Task 显示 `dispatch_state = Blocked`；`Pending` 且依赖全部 `Completed` 的 Task 显示 `Ready`；系统可按 `dispatch_state = ready` 查询待调度 Task。
21. `dispatch_state` 不写入 `tasks` 表，不进入 `events`；Task 从 `Blocked` 变为 `Ready` 不需要系统修改 `state`，由依赖派生。
22. 调度器可以重复向同一个 `Ready` Task 的事件流追加 `DispatchRequested`；workflow 幂等处理，已启动或已终止的 Task 不会重复产生效果。
23. 依赖永远不会完成时，依赖方保持 `Blocked`，不能进入 `InProgress`；PM 的等待池能发现并升级，但 PM 不能强制结束依赖方。
24. 创建依赖边与依赖终止并发时，不需要跨 Task 通知；依赖方的 `dispatch_state` 和门禁在读取时重新计算，不会出现依赖已终止但依赖方状态无法发现的情况。
25. 同一 Task 的全部输入、角色成员添加和触发事件由 `task-workflow` consumer 在同一 partition 内按 `seq` 串行处理；不同 partition 可以并行。
26. 事务型 consumer 的效果、效果事件和游标推进在同一事务；提交前崩溃、重试后不产生部分效果。
27. 命令路径先锁 consumer 游标、再锁 Task 行；与 dispatcher 并发时不死锁，同一触发事件不会被处理两次。
28. 子 Task 终止只向父 Task 的事件流追加 `ChildTerminal`，不锁父 Task；父 workflow 由父 partition 的 dispatcher 在父 Task 行锁内执行。
29. 没有跨 Task 的终止操作；父 Task 不能取消子 Task，也不存在终止级联。
30. 游标只推进到本次实际处理的触发事件，不跳过处理期间并发追加的事件；游标不出现在 `events` 或 `Task.operations` 中。
31. 新增一个非 Task 的 consumer 不需要修改事件生产者。
32. `Complete` 必须是效果列表中最后一个修改性效果；终止时原子设置 `state`/`result`、记录 `completed_at`、冻结 `stage`、清空 assignee，之后的修改性效果一律拒绝。
33. 父 Task 只由自己的 workflow 完成；存在未完成直接子 Task 时 `Complete` 被拒绝，没有强制终止或级联。

## 16. 风险与待决问题

1. **授权粒度**：`(workflow, stage, signal, actor, role)` 的具体规则格式未定；首期先实现维度和默认配置。
2. **无法停止卡住或失控的 Task**：首期没有取消，Task 只能由自己的 workflow `Complete`。如果 workflow 卡住、agent 失控或子 Task 永远不完成，父 Task 也无法完成；PM 只能升级或创建替代 Task，旧 Task 永久保留。若这成为现实问题，必须显式引入取消机制。
3. **流程定义表达**：首期 Rust 代码；是否需要 DSL、可视化编辑、版本回滚，后续决定。
4. **旧 Task 聚合**：当前代码里的 Task 是否被使用、如何迁移/删除，需要在实现前确认。
5. **PM 选择算法**：首期简单分配；容量、技能、成本、职责分离和故障转移未定。
6. **Requirement 生命周期**：目前只有 raw/analyzed/superseded 展示字段；需求分析是更新同一对象还是创建新对象，需确认。
7. **多 active actor 的完成语义**：任一 actor、全部 actor 或阈值达成，尚未定义；首期不设 per-actor 完成状态，复杂会签使用子 Task 或后续引入投票对象。
8. **成员移除**：首期 PM 不能移除角色成员，账户停用/离职时旧 actor 可能仍被 workflow 视为 active。PM 只能加入替代者，由 workflow 决定是否切换；移除语义、旧 `work` 和访问回收需要后续设计。
9. **空需求池**：需求发现产出为空时，需求分析 Task 如何退回/升级；可用自定义 `result` 或 attention_required stage。
10. **项目完成条件**：首期没有主动完成入口，项目在迭代循环中持续运行；未来接入 `project_review` 时再定义是否等待活跃迭代/发布、是否允许带尾完成。
11. **发布/项目复盘触发**：首期没有接入 Root；未来由哪个 workflow、在什么事件后创建 Release/ProjectReview Task，需要明确需求后再定义。
12. **附件存储与权限**：Git/对象存储的访问控制、Requirement 内容是否也走 Git，需按 ADR 0003 细化。
13. **外部创建 Task**：本设计不允许人类/智能体直接创建任意 Task；如果反馈需要直接进入 Task，需增加受控的反馈入口或由 Root 流程创建。
14. **workflow 升级**：Task 固定 workflow id；旧 workflow 保留策略、升级迁移和回放测试需明确。
15. **定时器/SLA**：首期无 timer；超时、提醒、自动升级需要后续事件类型。
16. **评论编辑/删除/线程**：首期只追加、扁平展示；如果需要编辑、删除或回复线程，需要补版本、软删除和审计规则。
17. **依赖可变性**：首期依赖只在创建时固定、之后不可变；如果后续需要运行中增加/替换依赖，必须补环检测、对已开始 Task 的影响、权限和审计规则。
18. **依赖永远不完成**：依赖方会一直 `Blocked`，没有取消或强制结束路径；PM 的等待池只能升级。默认 workflow 应如何升级、何时创建替代 Task，需要明确。依赖图本身不会自动改写。
19. **调度器触发与认领**：首期调度器轮询 `Ready` 并向事件流追加 `DispatchRequested`；是否引入专门的调度器、任务租约、抢占和优先级排序，后续决定。租约/认领应独立于 `TaskState` 和 `dispatch_state`。
20. **事件总线运维**：lag、毒事件、游标重置、订阅变更和新增 consumer 的起始位置见 [RFC 0004](0004-durable-event-bus.md) §15。首期没有 dead-letter；毒 `ChildTerminal` 或 `DispatchRequested` 会阻塞对应 Task 的 partition，需要人工处理。
21. **同步命令的事务长度**：命令路径在同一事务内处理该 partition 的待办触发事件；积压很大时事务会变长。批大小和超时策略需要与 RFC 0004 一起确定。
22. **父 Task 被子 Task 永久阻塞**：父 Task 的 `Complete` 要求所有直接子 Task 已 `Completed`；某个子 Task 永远不完成时，父 Task 也不能完成。首期没有取消或强制结束，只能人工介入或创建替代 Task；替代后原父子树仍然保留。
