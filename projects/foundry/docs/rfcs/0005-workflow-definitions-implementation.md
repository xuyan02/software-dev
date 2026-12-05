# RFC 0005 附录：持久化、管理 API 与编辑器实现

本文件承接[《RFC 0005：Workflow 定义》](0005-workflow-definitions.md)的 §7–§16：持久化模型、项目创建与根流程、管理 API、草稿与自动保存、可视化编辑器、校验规则、与实现的关系、实施计划、验收标准与风险。定义语言、运行时语义与版本解析留在主文档，节号保持不变。

## 7. 持久化模型

### 7.1 表结构

```sql
create table workflow_definitions (
    id                text primary key,
    owner_account_id  uuid references accounts (id),
    title             text not null,
    created_at        timestamptz not null default now(),
    updated_at        timestamptz not null default now()
);

create index workflow_definitions_owner_idx
    on workflow_definitions (owner_account_id, updated_at desc);
```

- `owner_account_id is null` 表示平台流程；非空表示账户流程。
- 没有 `project_id`、`deleted_at`、`status`；定义不删除，可见性由 owner 和版本决定。
- 标题允许重复；id 主键保证全局唯一。

```sql
create table workflow_versions (
    workflow_id              text not null references workflow_definitions (id),
    version                  integer not null check (version >= 1),
    body                     jsonb not null,
    published_by_account_id  uuid references accounts (id),
    published_at             timestamptz not null default now(),
    primary key (workflow_id, version)
);
```

- 已发布版本不提供 UPDATE/DELETE 路径；应用层只插入。
- 版本号连续递增；不要求数据库序列，使用 `max(version) + 1` 在草稿行锁内计算。
- `body` 是完整 AST；不存单独的 stage/role 表。
- `published_by_account_id` 为 null 仅表示“系统引导发布的平台内置 v1”；普通发布必须写入发布者账户，API 视图把这个值显示为“系统”。

```sql
create table workflow_drafts (
    workflow_id              text primary key references workflow_definitions (id),
    revision                 bigint not null default 1 check (revision >= 1),
    body                     jsonb not null,
    last_client_save_id      uuid,
    updated_by_account_id    uuid not null references accounts (id),
    updated_at               timestamptz not null default now()
);
```

- 每个定义最多一行草稿；草稿是共享的，不分分支、不按编辑器实例隔离。
- `revision` 是乐观并发版本；每次成功保存和发布都递增。
- `last_client_save_id` 用于自动保存重试的幂等判断；只保留最近一次成功的保存 id。

```sql
create table workflow_layouts (
    workflow_id              text primary key references workflow_definitions (id),
    layout                   jsonb not null default '{}'::jsonb,
    updated_by_account_id    uuid not null references accounts (id),
    updated_at               timestamptz not null default now()
);
```

- 每个定义一行布局，作用于该定义的所有版本；布局不是版本快照的一部分。
- 布局采用 last-write-wins，不参与草稿 revision，不产生审计事件。
- 未知 stage key 的坐标被忽略；缺失 stage 由编辑器自动布局。

Task 增加版本固定：

```sql
alter table tasks
    add column workflow_version integer not null default 1;

alter table tasks
    add constraint tasks_workflow_version_fk
    foreign key (workflow, workflow_version)
    references workflow_versions (workflow_id, version)
    not valid;

create index tasks_workflow_version_idx
    on tasks (workflow, workflow_version);
```

- 迁移时 `workflow_version` 默认 1；随后启动引导先播种 9 个平台 v1，再 `validate constraint`。任何 Task 的 workflow id 不在平台 v1 中时，校验失败并拒绝启动。
- `not valid` 允许迁移在播种前添加约束；新写入仍立即受 FK 检查，只有既有行延迟到 `validate constraint`。
- `tasks.workflow` 继续保存定义 id；与 `workflow_version` 一起构成固定版本。不新增 UUID 版本列。

项目增加 Root Task 引用：

```sql
alter table projects
    add column root_task_id uuid;

alter table projects
    add constraint projects_root_task_fk
    foreign key (root_task_id) references tasks (id)
    deferrable initially deferred;

create unique index projects_root_task_idx
    on projects (root_task_id)
    where root_task_id is not null;
```

- 项目创建事务中先写项目（带预生成的 `root_task_id`），再写 Root Task；延迟 FK 在提交时校验，避免项目 ↔ Task 的循环引用问题。
- 迁移从 `tasks` 中 `parent_id is null` 的唯一 Root Task 回填 `root_task_id`；没有 Root Task 的项目保持 null，并列入迁移报告，不能静默伪造 Root。

### 7.2 对象模型

持久化对象（只映射数据库列）：

```rust
pub struct WorkflowDefinitionDAO {
    pub id: WorkflowId,
    pub owner_account_id: Option<Uuid>,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub struct WorkflowVersionDAO {
    pub workflow_id: WorkflowId,
    pub version: u32,
    pub body: WorkflowBody,
    pub published_by_account_id: Option<Uuid>,
    pub published_at: Timestamp,
}

pub struct WorkflowDraftDAO {
    pub workflow_id: WorkflowId,
    pub revision: u64,
    pub body: WorkflowBody,
    pub last_client_save_id: Option<Uuid>,
    pub updated_by_account_id: Uuid,
    pub updated_at: Timestamp,
}

pub struct WorkflowLayoutDAO {
    pub workflow_id: WorkflowId,
    pub layout: WorkflowLayout,
    pub updated_by_account_id: Uuid,
    pub updated_at: Timestamp,
}
```

视图对象（组合 DAO 和派生数据，不写回）：

```rust
pub struct WorkflowDefinition {
    pub id: WorkflowId,
    pub title: String,
    pub owner: WorkflowOwner,
    pub latest_version: Option<u32>,
    pub draft_revision: Option<u64>,
    pub editable: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub enum WorkflowOwner {
    Platform,
    Account { account_id: Uuid, display_name: String },
}

pub struct WorkflowVersion {
    pub workflow_id: WorkflowId,
    pub version: u32,
    pub body: WorkflowBody,
    pub published_by_account_id: Option<Uuid>,
    pub published_by_display_name: String,
    pub published_at: Timestamp,
}

pub struct WorkflowVersionRef {
    pub workflow_id: WorkflowId,
    pub version: u32,
}

pub struct PinnedWorkflow {
    pub workflow_id: WorkflowId,
    pub version: u32,
    pub owner: WorkflowOwner,
    pub body: WorkflowBody,
}

pub struct WorkflowDraftView {
    pub workflow_id: WorkflowId,
    pub revision: u64,
    pub body: WorkflowBody,
    pub updated_by_account_id: Uuid,
    pub updated_at: Timestamp,
}

pub struct WorkflowLayout {
    pub positions: BTreeMap<StageKey, StagePosition>,
}

pub struct StagePosition {
    pub x: f64,
    pub y: f64,
}
```

AST 类型：

```rust
pub struct WorkflowBody {
    pub schema_version: u32,
    pub roles: Vec<RoleSpec>,
    pub initial_stage: Option<StageKey>,
    pub stages: Vec<WorkflowStage>,
}

pub struct WorkflowStage {
    pub key: StageKey,
    pub active_roles: Vec<RoleKey>,
    pub created: Vec<Action>,
    pub inputs: Vec<InputTransition>,
    pub child_terminal: Vec<ChildTerminalTransition>,
}

pub struct InputTransition {
    pub signal: SignalKey,
    pub when: Option<Guard>,
    pub actions: Vec<Action>,
}

pub struct ChildTerminalTransition {
    pub when: Option<Guard>,
    pub actions: Vec<Action>,
}

pub enum Action {
    SetState(TaskState),
    To(StageKey),
    CreateChild { workflow: WorkflowId, title: TitleTemplate },
    Complete { result: Option<TaskResult> },
}
```

- `RoleSpec` 中现有的 `&'static str` 改为拥有所有权的字符串或 `Arc<str>`；现有 `StageDef` 被 `WorkflowStage` 取代（包含 `active_roles`、`created`、`inputs`、`child_terminal`）。`InputSpec` 不再作为定义结构（输入没有 per-signal roles），`allowed_inputs` 从 stage 的输入转移派生。
- `TaskDAO` 增加 `workflow_version: u32`；`Task` 视图增加 `workflow_version`。`Task.repository.insert` 写入 `(workflow, workflow_version)`。
- `WorkflowContext` 继续只暴露 Task 快照、角色成员、依赖、子 Task 和效果缓冲区；解释器通过固定版本的 AST 读取 stage/role 声明。

### 7.3 内置流程的播种与迁移

9 个内置流程以 JSON 资源随二进制发布（例如 `crates/domain/workflows/*.json`，用 `include_str!` 编译进去）。启动时执行一次系统目录引导：

1. 对每个内置 id：如果 `workflow_definitions` 不存在，插入平台定义和 `version = 1` 的完整 AST；`published_by_account_id` 为 null，表示系统引导发布。null 只允许出现在平台内置 v1，普通发布必须写入发布者账户；API 视图显示为“系统”。这样不引入虚假账户，也不要求首次启动时已存在管理员。
2. 如果定义存在但 v1 不存在，插入 v1；如果 v1 已存在但 AST 与内置 JSON 不一致，启动失败。已发布版本不可变，代码更新不能静默改写 v1。
3. 如果内置 id 被非平台定义占用，启动失败。
4. 引导完成后执行 `alter table tasks validate constraint tasks_workflow_version_fk`；未知 workflow id 会导致启动失败。
5. 迁移回填 `projects.root_task_id`，并把没有 Root 的项目列入报告。

这个引导只处理**平台系统目录**，不创建用户项目、账户或业务数据；与“启动不播种业务数据”的原则不冲突。9 个内置流程的 v1 是系统目录的一部分，必须可重现地存在。

修改内置流程的正确方式：

- 通过平台管理员在流程管理界面发布新版本（推荐）；或
- 在发版时增加一个数据迁移，插入显式的新版本，绝不修改 v1。

本地开发可以重建测试数据库；生产环境不能通过改 JSON 文件让既有 v1 变化。

### 7.4 生命周期与事务

- **创建账户流程**：同一事务插入 `workflow_definitions` 和 `workflow_drafts`（revision = 1，body 为空或复制内容）；可选插入 `workflow_layouts`（复制来源布局）。
- **创建平台流程**（管理员）：同上，但 `owner_account_id = null`；未发布前只对管理员可见。
- **打开草稿**：如果草稿不存在，从最新已发布版本复制 body（没有版本则用空 AST）并插入 revision = 1；并发打开用 `on conflict do nothing` 后读取。
- **保存草稿**：`update workflow_drafts set body = $body, revision = revision + 1, ... where workflow_id = $id and revision = $expected`；影响行数为 0 即冲突。`last_client_save_id` 与请求相同则直接返回当前 revision，不重复应用。
- **发布**：`select ... for update` 锁定草稿行；校验 revision；完整校验 AST；插入 `version = max(version) + 1`；把草稿 revision 加 1、清空 `last_client_save_id`；写审计事件；提交。
- **布局保存**：`insert ... on conflict (workflow_id) do update set layout = excluded.layout, ...`；不加 revision 条件。
- **重命名**：更新 `workflow_definitions.title` 和 `updated_at`，写审计事件；不改变版本或草稿 revision。

### 7.5 审计事件

新增审计事件（不进入 `task-workflow` 订阅）：

- `WorkflowDefinitionCreated`
- `WorkflowTitleChanged`
- `WorkflowVersionPublished`

草稿自动保存和布局保存不逐条写入 `events`：前者频率高、属于工作副本；后者是展示元数据。发布版本本身是持久、不可变的审计事实；定义创建和重命名也进入审计。需要更细的草稿审计时再单独设计，不能把每 600ms 的自动保存写进审计日志。

## 8. 项目创建与根流程

### 8.1 请求

```http
POST /api/v1/projects
Content-Type: application/json

{
  "name": "Payments",
  "description": "部分退款",
  "root_workflow_id": "project"
}
```

- `root_workflow_id` 必填。控制台在表单中默认选中 `project`，但用户必须看见并提交这个选择；服务端不提供隐藏默认值。
- 服务端按会话账户校验候选：平台已发布流程，或该账户自己的已发布流程。不可见或未发布返回 `404 workflow_not_found` / `409 workflow_unpublished`，不泄露其他账户的定义。
- 解析根流程的最新已发布版本；在事务中固定。

### 8.2 原子创建

同一事务中：

1. 插入 `projects` 行，预生成 `root_task_id` 并写入；延迟 FK 暂不检查。
2. 插入 `ProjectCreated` 事件；payload 与现有项目创建路径保持一致。
3. 插入 Root Task：
   - `project_id` = 新项目；
   - `parent_id` = null；
   - `workflow` = `root_workflow_id`；
   - `workflow_version` = 解析出的最新已发布版本；
   - `title` = 项目名称；
   - `state` = `Pending`；
   - `stage` = null；
   - 无依赖、无角色成员。
4. 插入 Root Task 的 `TaskCreated` 事件，payload 包含 workflow id、version、title、`parent_id: null`、空依赖。
5. 提交。延迟 FK 在提交时校验项目 ↔ Root Task。

没有 Provisioning 状态：项目创建成功即 Active，Root Task 已存在。Root 的初始 `state`/`stage` 由根流程的 `created` 动作决定，不再在 `create_root` 里硬编码 `project`/`goal`/`InProgress`。

### 8.3 创建后的初始化

提交后，命令路径同步调用一次 `dispatcher.process(root_task_id, None)`，让响应中的项目/根 Task 反映初始化后的 stage。如果这次处理失败：

- 不回滚项目；`TaskCreated` 已在事件日志中，dispatcher 后续会重试；
- 返回 201，响应包含 `root_task_id`；控制台展示 Root Task 时能看到 `Pending` 或后续重试结果；
- 记录告警，不能把“项目已创建但 Root 尚未初始化”伪装成创建失败。

### 8.4 现有项目

已存在的项目不重新选择根流程、不迁移版本；它们的 Root Task 保留当前 `workflow`/`workflow_version`（迁移统一回填为 v1）。后续发布新版本不影响它们。

## 9. Workflow 管理 API

### 9.1 REST

所有路径以 `/api/v1` 开头；身份来自登录会话，不使用 `account_id` 路径参数。读接口对 Agent 账户开放可见范围；写接口只允许人类账户。

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/workflows` | 列出可见定义：平台已发布 + 自己的账户流程；管理员可见全部。支持分页。 |
| `POST` | `/workflows` | 创建账户流程（默认）；管理员可传 `scope=platform` 创建平台流程。可带 `copy_from`。 |
| `GET` | `/workflows/{id}` | 定义元数据、所有者、最新版本、草稿 revision（有权限时）、可编辑标记。 |
| `PATCH` | `/workflows/{id}` | 重命名标题。仅所有者（平台流程为管理员）。 |
| `GET` | `/workflows/{id}/versions` | 版本列表（版本号、发布者、发布时间）；不返回完整 body。 |
| `GET` | `/workflows/{id}/versions/{version}` | 读取某个不可变版本的完整 AST。 |
| `POST` | `/workflows/{id}/draft` | 打开/创建共享草稿；存在则返回，不存在则从最新版本复制。 |
| `GET` | `/workflows/{id}/draft` | 读取草稿；没有草稿返回 404。 |
| `PUT` | `/workflows/{id}/draft` | 保存草稿；要求 `If-Match` 和 `client_save_id`。 |
| `POST` | `/workflows/{id}/validate` | 对提供的 body 运行完整校验，不写入；供编辑器校验面板使用。 |
| `POST` | `/workflows/{id}/publish` | 发布当前草稿；要求 `If-Match`；返回新版本。 |
| `GET` | `/workflows/{id}/layout` | 读取定义布局。 |
| `PUT` | `/workflows/{id}/layout` | 保存布局；last-write-wins。 |
| `POST` | `/projects` | 创建项目；新增必填 `root_workflow_id`。 |

不提供：`DELETE /workflows/{id}`、`DELETE /versions`、`POST /rollback`、跨账户共享、草稿分支。定义永不删除；回滚通过发布旧内容实现。

#### 创建

```json
{
  "title": "我的迭代流程",
  "scope": "account",
  "copy_from": {"workflow_id": "iteration", "version": 1}
}
```

- `scope` 默认 `account`；`platform` 仅管理员。
- `copy_from` 必须是平台已发布版本；逐字复制 body 和布局到新草稿，不重写引用。
- 返回新定义和新草稿（revision = 1）。
- 标题必填、非空、最长 200 字符；允许重复。

#### 草稿保存

```http
PUT /api/v1/workflows/wf_019.../draft
If-Match: "7"
Content-Type: application/json

{
  "body": { "schema_version": 1, "roles": [], "initial_stage": null, "stages": [] },
  "client_save_id": "019..."
}
```

```json
{
  "revision": 8,
  "updated_at": "2026-11-04T10:00:00Z"
}
```

- `If-Match` 必填；缺失返回 `428 precondition_required`，格式错误返回 `400 invalid_if_match`。
- `client_save_id` 必填；如果它等于草稿的 `last_client_save_id`，直接返回当前 revision，不重复写入；否则按正常 `If-Match` 校验并保存。
- 保存只做结构解析和大小限制；语义校验不阻断保存，允许中间态。AST 字段类型错误返回 `422 workflow_invalid`。
- 冲突返回 `409 draft_conflict`，带 `current_revision` 和 `current_updated_at`。

#### 发布

```http
POST /api/v1/workflows/wf_019.../publish
If-Match: "8"
```

```json
{
  "version": 3,
  "revision": 9,
  "warnings": []
}
```

- 先按 `If-Match` 校验草稿 revision；不匹配返回 409。
- 对草稿 body 运行完整校验；有 error 返回 `422 workflow_invalid`，不插入版本、不改草稿 revision。
- 成功插入 `version = 3`，草稿 revision 递增；发布快照是草稿 body 的副本。
- 发布不自动清理草稿；草稿继续作为下一版本的工作副本。

#### 校验

```http
POST /api/v1/workflows/wf_019.../validate
Content-Type: application/json

{ "body": { ... } }
```

```json
{
  "errors": [
    {"path": "stages[1].inputs[0].actions[0].to", "code": "unknown_stage", "message": "stage 'revieww' does not exist"}
  ],
  "warnings": [
    {"path": "stages[2]", "code": "unreachable_stage", "message": "stage is not reachable from the initial stage"}
  ]
}
```

校验是无副作用的，使用与发布完全相同的校验器；错误路径用于编辑器定位。

### 9.2 错误码

| HTTP | code | 含义 |
|---|---|---|
| 400 | `invalid_if_match` | `If-Match` 格式错误。 |
| 400 | `invalid_request` | JSON、字段或分页参数非法。 |
| 403 | `workflow_forbidden` | Agent 账户写定义；非所有者写；管理员修改他人账户流程。 |
| 404 | `workflow_not_found` | 定义不存在或对当前账户不可见。 |
| 409 | `draft_conflict` | 草稿 revision 不匹配。 |
| 409 | `draft_not_found` | 发布时没有草稿。 |
| 409 | `workflow_unpublished` | 项目根流程没有已发布版本。 |
| 413 | `workflow_too_large` | AST 超过大小限制。 |
| 422 | `workflow_invalid` | AST 结构或语义校验失败；响应含 `errors`/`warnings`。 |
| 428 | `precondition_required` | 保存或发布缺少 `If-Match`。 |

工作流定义的读取权限错误使用 404，不使用 403，以避免泄露账户流程的存在；对**可见但不可写**的对象（普通用户写平台流程、管理员写他人账户流程）使用 403；对**完全不可见**的对象（其他账户的私有流程）读写都使用 404。

### 9.3 MCP 与 CLI

MCP 只增加只读工具：

- `list_workflows`
- `get_workflow`（可指定版本；不返回草稿）

不增加创建、修改、发布、复制工具；Agent 账户不能写定义，平台流程由人类管理员维护。这保持 RFC 0003 的约束。

CLI：

```bash
foundry workflow list
foundry workflow show <ID> [--version N]
foundry workflow publish <ID>
foundry project create --name "Payments" --root-workflow project
```

CLI 不提供 AST 直接编辑；结构化编辑在 Web 编辑器中完成，CLI 只做查看、发布和项目创建。`workflow publish` 使用当前草稿，需要草稿已通过 Web/API 编辑并满足校验。

### 9.4 Web

- 控制台导航新增“流程”；`/workflows` 是服务端渲染的列表页：
  - “平台流程”：已发布的平台流程；普通用户显示“查看”和“复制到我的账户”；管理员显示“编辑”。
  - “我的流程”：当前账户的账户流程，显示最新版本、草稿状态、编辑/发布入口。
  - 管理员额外显示“新建平台流程”和未发布的平台草稿。
  - “新建流程”：空白创建或从平台流程复制。
- 编辑器 SPA：`/workflows/editor/{id}`；只读版本：`/workflows/editor/{id}/versions/{version}`。
- 项目创建表单增加必填的“根流程”选择器，分组展示“平台流程”和“我的流程”，默认选中 `project`。服务端再次校验，不能只信表单。
- 控制台其余页面继续保持服务端渲染、无 JavaScript；流程编辑器是唯一的 SPA 区域。

## 10. 草稿、自动保存与发布

### 10.1 草稿模型

- 每个定义一份共享草稿；没有分支、没有“我的草稿”。
- `revision` 是单调递增整数；创建时为 1，每次成功保存或发布加 1。
- 草稿 body 可以暂时语义无效（缺少 stage、引用不存在等），但必须能解析为 AST 结构；编辑器允许中间态，发布才强制完整校验。
- 打开草稿时，如果不存在，从最新已发布版本复制 body；没有版本时使用空 AST。并发打开不能产生两份草稿（主键 + `on conflict do nothing`）。
- 草稿不随发布删除；发布后它继续作为下一版本的工作副本。
- 放弃修改不是独立 API：编辑器载入最新发布版本并保存即可；这会正常产生一个新 revision。

### 10.2 自动保存

编辑器在本地维护 AST，按以下策略保存：

1. 用户编辑后 600ms 防抖保存；从第一次未保存编辑起最多 5 秒必须尝试一次（最大等待），避免持续输入导致永不保存。
2. `Ctrl/Cmd+S` 立即保存。
3. 同一时刻只允许一个保存请求在途；保存期间的编辑标记为 dirty，完成后立即安排下一次保存。
4. 每次保存生成 `client_save_id`（UUID），同一个请求体的重试复用同一个 id；有新编辑时生成新 id。
5. 保存请求带 `If-Match: "<当前 revision>"`；成功后将 revision 更新为响应值。
6. 网络错误或 5xx 使用指数退避重试（1s、2s、4s、8s，上限 30s），状态栏显示“保存失败，重试中”。4xx 不自动重试。
7. 页面隐藏（`visibilitychange` → hidden）或 `pagehide` 时，如果有未保存内容，发送一次 `fetch(..., { keepalive: true })` 的最后保存；body 过大导致 keepalive 失败时，依赖 localStorage 备份。
8. 有未保存内容时注册 `beforeunload` 提示。

保存状态在工具栏显示：已保存、保存中、未保存、保存失败、冲突。

### 10.3 冲突

- 409 `draft_conflict` 表示另一个标签页、另一个编辑器或发布操作已经推进了 revision。
- 编辑器立即停止自动保存，显示冲突横幅，不自动合并。选项：
  - **载入服务端版本**：丢弃本地未保存修改，加载服务端草稿；
  - **用我的版本覆盖**：二次确认后，用服务端返回的当前 revision 作为 `If-Match`，把本地 body 保存为新 revision。覆盖是显式的、破坏性的，不做字段级合并。
- 多标签页编辑同一草稿时，后保存者会收到冲突；没有实时协作或锁。
- 发布也会递增 revision；编辑器发布成功后更新本地 revision，避免下一次保存误冲突。

### 10.4 localStorage 崩溃备份

- 每次本地编辑后（防抖前）尝试写入 `foundry.workflow-draft.{workflow_id}`：
  ```json
  {
    "revision": 7,
    "body": { ... },
    "client_save_id": "019...",
    "savedAt": "2026-11-04T10:00:00Z"
  }
  ```
- 读取和写入都包在 try/catch 中；隐私模式、配额不足或存储被禁用时静默降级，不能影响编辑。
- 打开编辑器时，如果本地备份的 revision 与服务端草稿相同但 body 不同，或本地 revision 更新（崩溃前未保存），提示“恢复未保存的修改”/“丢弃本地备份”。
- 成功保存、成功发布或用户明确丢弃后清除对应 key。
- localStorage 只做本机崩溃恢复，不作为共享状态；服务端草稿才是权威。

### 10.5 发布流程

1. 编辑器先 flush 未保存修改，等待保存完成；如果保存失败或冲突，不能发布。
2. 调用 `POST /validate` 或直接发布；发布服务端会重新运行完整校验，编辑器不能绕过。
3. 发布请求带当前 `If-Match` revision。
4. 校验错误：停在编辑器，展示错误路径；不产生版本，草稿不变。
5. 发布成功：显示新版本号和时间；版本列表刷新；草稿 revision 更新；继续编辑。
6. 发布是显式动作；自动保存永远不会触发发布。

### 10.6 布局

- 布局独立保存，不参与草稿 revision，不阻塞保存/发布。
- 客户端在节点拖动后 1s 防抖 `PUT /layout`；last-write-wins。失败静默重试或提示，但不影响 AST 保存。
- “自动布局”用 dagre 重新计算位置并保存；手动位置覆盖自动结果。
- 布局按定义保存，作用于所有版本；旧版本中不存在的 stage 坐标被忽略，新 stage 自动布局。
- 布局不写入 `workflow_versions`；发布不会快照布局。

## 11. 可视化编辑器

### 11.1 技术栈与部署

- 源码目录：`web/workflow-editor/`。
- 技术栈：Vite + React + TypeScript + `@xyflow/react`（React Flow）+ `@dagrejs/dagre`。
- React Flow 提供节点/边渲染、拖拽、缩放、连接手柄和自定义节点；dagre 提供自动布局。编辑器不自己实现图形交互基础设施。
- 构建：`npm ci && npm run build` 输出 `web/workflow-editor/dist/`。
- 服务：control-plane 从配置的静态目录（默认 `web/workflow-editor/dist/`）提供 `/workflows/editor/`；SPA 路由回退到 `index.html`。静态目录缺失时，`/workflows/editor/*` 返回 503 并提示构建前端；控制台列表页和 API 不受影响。
- 开发：Vite dev server 以 `/workflows/editor/` 为 base，`/api` 代理到 control-plane。
- Rust workspace 的 `cargo build/test` 不依赖 Node；前端构建在 CI/部署阶段单独执行。控制台的其余部分继续内嵌 HTML，不增加 JavaScript 构建步骤。

### 11.2 AST 与画布的映射

| 画布元素 | AST |
|---|---|
| Start 节点 | `initial_stage` |
| Stage 卡片节点 | `stages[i]`；标题显示 `key`，副标题显示 `active_roles` |
| 卡片内的转移行 | `stages[i].transitions[j]`；显示 `on` 脚本摘要与 `run` 摘要（RFC 0007） |
| 卡片内的创建行动作 | `stages[i].created`（任意 stage 都可声明，RFC 0006 §3.6） |
| 边 Stage → Stage | `transitions[j].to`；标签显示 `on` 摘要 |
| 边 Stage → End | `to: "ended"`（`complete` 效果已由 `to: "ended"` 取代，RFC 0006 §3.6）；标签显示 result |
| 无边的行 | 没有 `to` 的转移；卡片内显示“停留”图标 |
| 角色面板 | 顶层 `roles` |
| 校验面板 | 服务端校验结果，按 AST 路径定位 |

规则：

- 边完全由 `to`/`complete` 派生；没有独立的边数据，也没有“布局边”或“手工边”。
- 同一对 stage 之间可能有多条边（不同 signal/guard）；React Flow 渲染平行边，边选中后定位到对应行。
- 自 stage 的“停留”转移不画自环；在卡片行内显示，避免画布噪音。
- End 节点是共享的终止标记，不是 stage；`complete` 动作指向它。
- 节点位置只来自布局，不写入 AST。

### 11.3 编辑交互

- **Stage**：工具栏“添加 stage”生成 `stage_1` 等 key，选中后可改 key、编辑 `active_roles`。
- **Role**：角色面板添加/删除 role；删除被 stage 引用的 role 时阻止并定位引用。
- **Input 转移**：卡片内“添加输入”选择或输入 signal，创建带空 actions 的行；可在行内添加 `to`、`create_child`、`complete`，或拖拽阶段手柄创建默认 `signal_1` 的输入转移并打开检查器。
- **Child terminal 转移**：卡片内“添加子 Task 分支”，用结构化 guard 构建器选择 child workflow、result；可添加 `to`/`create_child`/`complete`。
- **Created 动作**：只在初始 stage 显示，可添加 `set_state`、`create_child`、`complete`；不能添加 `to`。
- **检查器**：右侧面板编辑选中 stage/role/transition 的字段；guard 使用结构化构建器（all/any/not + `==`/`!=`/`in`/`not_in`，字段和 `count_children` 选择），child title 使用模板编辑器（字面量 + 字段/整数插值），不提供自由文本表达式编辑器。
- **删除**：删除 stage 前检查引用（`to`、`initial_stage`），有引用时要求先改目标或取消；删除转移行即删除对应 AST 条目；删除边删除其对应的单条转移，不删除同目标的其他转移。
- **排序**：输入转移和 child terminal 分支可上下移动；顺序影响匹配优先级，必须在 UI 中明确提示。
- **Undo/Redo**：本地内存栈（最近 100 次修改），不跨刷新、不服务端持久化；自动保存不产生独立 undo 项。
- **Auto-layout**：dagre 从左到右布局；用户拖动后保存布局；提供“重新自动布局”按钮。
- **只读模式**：平台流程对普通用户、所有已发布版本、以及管理员查看他人账户流程时只读；隐藏编辑控件，保留缩放、版本切换、复制到我的账户（仅平台已发布版本）。

### 11.4 校验面板与发布

- 保存成功后调用校验接口；结果按 error/warning 分组，点击条目定位到 stage/行。
- 发布按钮在存在 error、保存失败、冲突或未保存修改时禁用；禁用原因在按钮旁说明。
- 发布成功后显示版本号；版本下拉可切换到只读历史版本；历史版本不提供编辑，只提供复制（平台）或返回草稿（自己的流程）。
- 校验延迟不影响输入；用递增的本地 token 丢弃过期响应。

### 11.5 版本查看与复制

- 版本列表显示版本号、发布者、发布时间；选择版本加载只读 AST + 定义布局。
- 平台流程的“复制到我的账户”调用 `POST /workflows` 的 `copy_from`；复制成功后跳转到新账户流程的草稿。
- 自己的账户流程在历史版本页只读；返回草稿继续编辑。不能从旧版本开新草稿；要回退，复制旧 body 到当前草稿并发布。
- 版本 diff 是后续增强：前端可获取两个版本 AST 做结构化对比，不需要新 API；本期不做也可以，先保证版本可读和可复制。

## 12. 校验规则

> **已失效（2026-12-04）**：本节按 §4 的旧语言写成（`inputs`/`signal`/`guard`/`complete`/初始 stage 的 `created`）。当前发布校验见 [RFC 0007](0007-workflow-script-syntax.md) §8 与 `crates/domain/src/task/definition/validate.rs`；错误码以代码为准。

### 12.1 Error（阻止发布）

1. `schema_version != 1`。
2. `stages` 为空；`initial_stage` 为空或不在 `stages` 中。
3. stage key 重复、为空或不符合 `[a-z][a-z0-9_]*`。
4. role key 重复、为空或格式非法；`kind` 未知；`max_actors` 存在时小于 1 或小于 `min_actors`。
5. `active_roles` 引用未声明 role，或重复。
6. 非初始 stage 的 `created` 非空。
7. `set_state` 出现在 `created` 之外；`set_state` 不是 `in_progress`；同一动作列表出现多次。
8. `to` 出现在 `created`；target 不存在；target 等于当前 stage；同一列表出现多次；与 `complete` 同时出现。
9. `complete` 出现多次；不是列表最后一项；与 `create_child` 同时出现。
10. `create_child.workflow` 或 `count_children` 参数为空、格式非法、不在作用域、目标无已发布版本（自身除外）。
11. `create_child.title` 模板语法错误、引用了不可用字段、类型错误。
12. `signal` 为空或格式非法。
13. guard 使用了未知字段/操作符/函数；类型不匹配；在错误的触发上使用 `trigger.child.*`；嵌套超过 20。
14. 同一 signal 的无条件转移后面还有带 guard 的同 signal 转移；child terminal 的无条件条目后面还有条目。
15. AST 超过大小或数量限制。
16. 未知 JSON 字段（防止拼写错误被静默忽略）；结构无法反序列化。

### 12.2 Warning（允许发布）

1. stage 从初始 stage 不可达。
2. stage 声明了 input 但 `active_roles` 为空（合法但无人能发）。
3. 非终止 stage 没有 outgoing `to`/`complete`，也没有 child terminal 分支（可能是刻意等待升级，例如 `attention_required`）。
4. role 声明了但从未在 `active_roles` 中使用（可能是预留）。
5. `min_actors = 0` 且 role 只在输入 stage 使用（提示可能无人可动）。

Warning 不阻止发布，但编辑器和发布响应都应返回；发布方可以确认接受。Error 和 Warning 使用同一套路径格式，便于定位。

### 12.3 运行期检查

即使发布校验通过，运行时仍保留：

- 依赖未全部 `Completed` 时拒绝 `InProgress`/`Complete`；
- 子 Task 未全部 `Completed` 时拒绝 `Complete`；
- `Complete` 是最后一个修改性效果；
- active actor 必须绑定且角色合法；
- `to` 的 stage 必须存在于固定版本；
- 子流程版本解析失败时使事件处理失败，不能创建部分状态的子 Task。

## 13. 与现有实现的关系

### 13.1 对 RFC 0003 的修订

本 RFC 明确取代或修订以下内容：

1. RFC 0003 §1.2、§4.1、§16：workflow 不再只能是受信任的 Rust 代码；本期实现声明式 AST 和可视化编辑器。解释器仍是受信任代码，AST 不能执行任意代码。
2. RFC 0003 §2 不变量 2、§3.1：Task 不只固定 workflow id，而是固定 `(workflow id, workflow version)`。
3. RFC 0003 §4.1：`TaskWorkflow` 的 `'static` 注册表被固定版本的 `DefinitionWorkflow` 取代；`RoleSpec` 改为拥有所有权，`StageDef` 被 `WorkflowStage` 取代，输入不再有 per-signal roles。
4. RFC 0003 §4.2：`ActorBound` 不再作为可编写触发，而是由 stage `active_roles` 隐式激活；`DispatchRequested` 仍是平台唤醒，不是定义触发。
5. RFC 0003 §3.2 / §4.1：stage 的 action/role 声明被 `active_roles` 和 stage-local transitions 取代；没有 per-transition `activate` 列表。
6. RFC 0003 §11.1：新增 workflow 定义/版本/草稿/布局表；Task 增加 `workflow_version`；项目增加 `root_task_id`。
7. RFC 0003 §12.1：`POST /projects` 增加必填 `root_workflow_id`；新增 workflow 管理 API。
8. RFC 0003 §7.1：Root Task 不再硬编码 `workflow = project`、`state = InProgress`、`stage = goal`；项目创建必须选择根流程，Root 的初始状态由根流程的 `created` 动作决定。
9. RFC 0003 §16 风险 14：workflow 升级由版本固定和发布流程解决，不再需要“升级使用新 workflow id”。
10. RFC 0003 §13.2 的旧 Issue 迁移仍适用；如果旧项目/Task 使用 legacy workflow id，迁移必须为这些 id 提供已发布 v1，否则启动失败并报告，不能静默改写。

不改变的部分：

- Task 的 `state`/`stage`/`result`/依赖/调度状态；
- 事件总线、consumer 游标、调度器和事务边界；
- `Complete` 的唯一终止地位、依赖门禁、子 Task 完成门禁；
- 取消策略（仍然没有取消）；
- PM 只能绑定角色成员、不能修改定义；
- `work` 的既有存储字段和可见性规则（但本期没有定义语言/API 写入路径）。

### 13.2 9 个内置流程

9 个内置流程成为平台定义的 v1：

| id | 标题 | 结构 |
|---|---|---|
| `project` | Project lifecycle | Root；创建生命周期子 Task；迭代循环；失败转 `attention_required`。 |
| `goal_clarification` | Goal clarification | `work` → `awaiting_acceptance`；approved 完成，rejected 退回。 |
| `requirements_discovery` | Requirements discovery | 同上，worker = `discoverer`。 |
| `requirements_analysis` | Requirements analysis | 同上，worker = `analyst`。 |
| `architecture_design` | Architecture design | `work` → `review` → `awaiting_acceptance`；review 拒绝退回 work。 |
| `roadmap` | Roadmap | `work` → `awaiting_acceptance`；worker = `planner`。 |
| `iteration` | Iteration | `planning` → `implementation` → `review` → `acceptance`；changes/reject 退回 implementation。 |
| `release` | Release | `candidate` → `verification` → `approval` → `deployment` → `observation`；失败退回 candidate；完成 result = `released`。 |
| `project_review` | Project review | `work` → `awaiting_acceptance`；保留模板，暂未接入 Root。 |

- 内置流程的 Rust `TableWorkflow`/`ProjectWorkflow` 被删除或仅保留为测试夹具；生产路径只使用 JSON v1。
- 在删除 Rust 实现前，用现有实现的输出生成 golden fixtures，覆盖 `created`、`ActorBound`、各 input、child terminal、complete、iteration 编号和失败分支；新解释器必须逐项一致。
- `project` 的 stage-local child terminal 分支按 stage 复制失败兜底；内置 Root 每个 stage 只创建一个对应子 Task，行为与旧全局匹配一致。
- `project` 的初始 stage 从 `created` 的 `set_state` 启动；旧实现硬编码的 `InProgress`/`goal` 不再存在于 `create_root`。
- `iteration` 的标题模板 `Iteration {count_children('iteration') + 1}` 复刻旧的 `children.filter(workflow == iteration).count() + 1`。

### 13.3 代码影响

- 新增 domain 类型：`WorkflowBody`、`WorkflowStage`、`InputTransition`、`ChildTerminalTransition`、`Action`、`Guard`、`TitleTemplate`、`WorkflowVersionRef`。
- 新增 `DefinitionWorkflow` 解释器、AST 校验器和 title template/guard 求值器。
- `WorkflowRegistry` 改为 `WorkflowCatalog`：
  - `pinned(id, version) -> Arc<PinnedWorkflow>`，其中包含 body 和定义所有者；
  - `latest_published(id) -> Option<WorkflowVersionRef>`；
  - `resolve_child(owner_scope, id) -> WorkflowVersionRef`。
  固定版本可永久缓存；最新版本解析走数据库。
- `TaskDAO`/`Task` 增加 `workflow_version`；`TaskRepository::insert` 写入该列。
- `TaskService` 的视图改为从固定版本读取 `role_specs`，并把 `allowed_inputs` 定义为“当前 stage 声明的 signal 集合，且查看者是 active actor”；不再按 per-signal roles 过滤。
- `runtime::authorize_input` 改为校验“发送者是 active actor，且 signal 出现在当前 stage 的输入转移中”；不再使用 per-signal roles。
- `create_root` 改为“由项目创建用例传入根流程 id 和版本”，不再硬编码 `project`/`goal`/`InProgress`。
- `PostgresTaskDispatcher` 在应用 `CreateChild` 时解析并写入子 Task 版本；解析和插入在同一事务。
- `ProjectService::create` 与 `TaskService::create_root` 合并为一个原子用例，或由新的项目创建服务协调；仓库层提供 `create_project_with_root` 事务方法。
- 新增 `WorkflowService`（定义、草稿、版本、发布、布局、校验）和对应的 repository ports。
- API 路由新增 workflow 管理；`create_project` 请求/表单增加根流程。
- 控制台新增流程列表和项目根流程选择器；SPA 静态服务新增。

### 13.4 现有数据迁移

1. 应用 `0007_workflow_definitions.sql`：创建定义/版本/草稿/布局表；给 `tasks` 加 `workflow_version default 1` 和 `not valid` FK；给 `projects` 加 `root_task_id`、延迟 FK 和唯一索引。
2. 启动引导播种 9 个平台 v1；校验已有 v1 与内置 JSON 一致。
3. `validate constraint tasks_workflow_version_fk`；未知 workflow id 使启动失败并输出清单。
4. 回填 `projects.root_task_id`；没有 Root Task 的项目进入迁移报告。
5. 现有 Task 不改状态、stage、事件或 consumer 游标；它们只是从“按 id 查 Rust 注册表”变为“按 `(id, 1)` 查平台 v1”。
6. 现有项目不重新初始化 Root，不重新发送 `TaskCreated`。

## 14. 实施计划

### 阶段 0：评审与冻结

- 评审本 RFC，确认 AST schema、作用域、版本固定和编辑器范围。
- 确认 `workflow_version` 的持久化形式、内置 v1 播种方式和现有数据迁移报告。
- 冻结 AST v1；后续变更必须通过新 schema 版本，不能静默改字段含义。

### 阶段 1：解释器与内置定义

- 实现 AST 类型、guard/title template 求值、校验器。
- 实现 `DefinitionWorkflow`，保持 `WorkflowContext`/`Effect` 边界。
- 把 9 个内置流程写成 JSON v1。
- 用旧 Rust 实现生成 golden fixtures，做 parity 测试；删除生产路径的 `TableWorkflow`/`ProjectWorkflow`。
- 覆盖：created 初始化、ActorBound 激活、input 授权/未声明/guard 不匹配、child terminal 分支、complete、iteration 编号、release 结果。

### 阶段 2：持久化与版本固定

- 迁移 `0007`；启动播种与 v1 一致性校验；FK `validate`。
- `WorkflowCatalog`、固定版本加载、子流程版本解析。
- `TaskDAO`/`Task` 增加 `workflow_version`。
- 项目创建原子用例：根流程选择、最新版本解析、项目 + Root Task + `TaskCreated`。
- 迁移现有 Task/项目；更新 Postgres/内存 adapter 和测试。
- 验收：现有 Task 按 v1 运行；新项目根流程固定；子流程版本按定义所有者作用域解析。

### 阶段 3：管理 API 与控制台

- `WorkflowService`：列表、读取、创建、复制、重命名、草稿、校验、发布、布局。
- 权限：人类写、Agent 读、账户私有、管理员平台管理。
- API 错误码和 `If-Match`/`client_save_id` 语义。
- 控制台“流程”列表、“新建/复制”表单、项目根流程选择器。
- MCP 只读工具；CLI 查看/发布/项目创建。
- 测试：权限矩阵、跨账户引用拒绝、根流程候选、未发布错误、原子创建。

### 阶段 4：SPA 编辑器

- 搭建 `web/workflow-editor/`：Vite + React + TypeScript + React Flow + dagre。
- 静态服务 `/workflows/editor/` 和 SPA fallback。
- Stage 卡片、Start/End、派生边、角色面板、检查器、结构化 guard 编辑器、title template 编辑器。
- 自动保存：防抖、最大等待、单请求、重试、幂等 id、keepalive、localStorage、beforeunload。
- 冲突横幅（载入/覆盖）、发布流程、校验面板、布局保存、自动布局。
- 只读版本页、复制到我的账户。
- 前端测试（组件/交互）和端到端测试（创建 → 编辑 → 保存 → 冲突 → 发布 → 项目创建）。

### 阶段 5：完善与运维

- 版本 diff、undo/redo 打磨、快捷键、可访问性。
- 管理员平台流程创建/发布界面。
- 定义配额、metrics（草稿保存延迟、发布失败、固定版本缓存命中）。
- 文档：AST 参考、编辑器使用说明、迁移 runbook、内置流程说明。
- 端到端：9 个内置流程的项目生命周期、迭代 1/2、失败分支、账户私有流程、平台复制、管理员发布新版本后 Root 不受影响、子 Iteration 使用新版本。

质量门禁沿用仓库标准：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；Postgres 集成测试在无 `TEST_DATABASE_URL` 时跳过。前端增加 `npm run lint`、`npm run test`、`npm run build`（在 CI/前端阶段执行，不进入 cargo 测试）。

## 15. 验收标准

1. workflow 定义以 AST 为唯一真相；流程图完全由 AST 派生，编辑流程图产生 AST 修改，不存在独立的图数据或双向同步。
2. 9 个内置流程以平台 v1 存在，行为与旧 Rust 实现逐项一致；旧实现生成 golden fixtures 并通过 parity 测试。
3. 项目创建必须提交 `root_workflow_id`；控制台默认选中 `project`，服务端不提供隐藏默认。
4. 项目行、Root Task 行和 `TaskCreated` 事件在同一事务创建；不存在 Provisioning 状态。
5. Root Task 固定创建时的根流程版本；之后发布新版本不改变 Root 的行为。
6. 子 Task 固定创建时对定义所有者作用域可见的最新已发布版本；`iteration` 平台 v2 发布后，新的 Iteration 子 Task 固定 v2，旧 Iteration 和 Root 不受影响。
7. 平台定义只能引用平台定义；账户定义只能引用平台和同账户定义；跨账户引用在发布时返回 422。
8. 账户流程只对所有者账户和平台管理员可见；其他账户的列表、详情、项目候选和运行时解析均不可见。
9. 平台管理员可以读取账户流程，但不能编辑或发布它；账户所有者可以编辑/发布自己的流程。
10. 平台流程对所有已认证账户可见；普通用户只读，管理员可编辑/发布；管理员可以创建新的平台流程。
11. workflow id 全局唯一且不可变；标题可重复；不存在覆盖、同 id 或项目级定义。
12. 已发布版本不可变；定义和版本不删除；每次发布版本号递增。
13. 从平台复制生成新的账户 id 和独立草稿；源平台流程更新不传播，副本发布不影响平台。
14. 只有人类账户可以创建、编辑、发布、复制定义；Agent 账户写操作返回 403，MCP 没有写工具。
15. 定义语言只有 `created`、`input`、`child_terminal` 触发；`actor_bound` 由 `active_roles` 隐式激活；`dispatch_requested` 不可编写。
16. `active_roles` 进入 stage 时激活所有绑定成员；绑定新成员时如果其 role 在当前 `active_roles` 中则重新计算；定义不能指定具体账户或 `work`。
17. 输入授权是 stage 级：active actor 可以发送当前 stage 声明的任意 signal；未声明 signal 返回 `InvalidSignal`；所有 guard 不匹配时输入被接受但无效果。
18. `to` 原子地设置 stage 和激活目标 stage 的 `active_roles`；`complete` 原子设置终止状态、result、completed_at、冻结 stage、清空 active actors。
19. `complete` 必须是动作列表最后一项；与 `create_child` 同列表、或有未完成子 Task 时被拒绝。
20. `create_child` 的标题模板支持 `count_children('iteration') + 1` 并生成正确的迭代编号；生成标题为空或超长时发布校验拒绝。
21. 草稿每个定义一份，带 revision；保存要求 `If-Match` 和 `client_save_id`；重复的保存 id 不重复应用。
22. 自动保存在 600ms 防抖、5s 最大等待、单请求、指数退避下工作；页面隐藏时尝试 keepalive；崩溃后从 localStorage 恢复。
23. 冲突返回 409；编辑器显示载入/覆盖选项，不自动合并；发布也推进 revision。
24. 发布前完整校验；error 阻止发布并返回路径；warning 允许发布并返回；校验接口无副作用。
25. 布局独立保存、last-write-wins、不进入版本；发布不需要保存布局。
26. 编辑器是独立 SPA，静态资源挂载在 `/workflows/editor/`；控制台其余页面保持服务端渲染、无 JavaScript。
27. Stage 卡片显示 `active_roles` 和输入/子 Task 终止行；边由 `to` 派生；`complete` 指向 End；“停留”转移不画自环。
28. 校验面板可定位错误到 stage/转移行；发布按钮在 error、冲突或未保存时禁用并说明原因。
29. 现有 Task 迁移后固定 v1，状态/stage/事件/游标不变；现有项目不重新初始化 Root，不重新发送 `TaskCreated`。
30. 项目创建、Task 运行时、事件总线和调度器的既有测试全部通过；Postgres 集成测试在无 `TEST_DATABASE_URL` 时干净跳过。
31. 平台流程未发布版本不可作为项目根流程；账户流程未发布版本不可作为根流程或子流程引用。
32. 账户停用后，已有项目和 Task 继续按固定版本运行；其他账户不能使用其流程；管理员仍可读取。

## 16. 风险与待决问题

1. **AST 表达力与 per-signal 授权**：v1 的输入授权是 stage 级，不能在一个 stage 内为不同 signal 指定不同角色。内置流程不受影响；如果真实流程需要更细授权，必须拆 stage 或引入新 schema 版本，不能偷偷在 guard 里模拟。
2. **子 Task 依赖缺失**：AST v1 的 `create_child` 不暴露 dependencies。需要定义表达式来引用同一事件中先创建的子 Task id；在出现明确流程需求前不引入。
3. **没有实时协作**：共享草稿 + revision 只能检测冲突，不能合并。多标签页/多人编辑需要显式载入或覆盖；如果协作成为高频需求，再设计分支/合并或实时协同，不能在本期用自动合并掩盖。
4. **草稿和版本存储增长**：定义不删除、草稿每次保存只保留最新 body，版本永久保留。大量账户流程和频繁发布会增长；后续可增加账户配额和归档策略，但不能删除已发布版本。
5. **内置 v1 不可变**：代码发布不能静默修改已播种的 v1；必须发布新版本或写数据迁移。这会让修复内置流程多一步，但保证旧 Task 可重现。
6. **定义质量**：AST 允许自引用和相互引用，可能产生很深的 Task 树；本期靠人类编写和发布校验，未设递归深度/子 Task 配额。平台后续应增加账户级配额和运行时保护。
7. **编辑器性能**：React Flow 在数百节点内表现良好；v1 限制 200 stage。超大定义的卡片内行数和边数量仍可能影响体验；需要折叠、过滤和分组。
8. **布局跨版本共享**：stage 重命名后旧坐标可能失效，缺失 stage 自动布局，未知坐标忽略。这是可接受的展示降级；如果要求“每个版本固定布局”，需要把布局纳入版本快照，但这会破坏“布局不产生版本”的简化。
9. **`work` 字段遗留**：Task 模型仍有 `TaskActorDAO.work`，但本期没有定义/API 写入路径；旧数据可能保留。是否移除该列、如何迁移历史 `work`，需要单独决定；本期只保证 workflow 激活不写 `work`。
10. **平台管理员读取账户流程**：管理员可读所有账户流程，这是运维/审核需要，但也意味着账户流程不是对平台完全不可见。若需要更强的租户隔离，应改为管理员仅在明确授权下读取；本期按“所有者 + 管理员”设计。
11. **账户所有权转移**：本期不支持 workflow 转让或账户合并。账户停用后流程保留但不可编辑；如果业务需要转移，必须设计显式转让操作和审计，不能直接改 `owner_account_id`。
12. **旧 legacy workflow**：迁移要求所有现有 Task 的 workflow id 都有平台 v1；如果部署中存在 RFC 0003 的 `legacy_project_v1`/`legacy_issue_v1` 等 id，必须一并提供 v1 或先完成旧数据迁移，否则启动会拒绝。迁移报告必须列出未知 id，不能静默丢弃 Task。
13. **发布并发**：发布通过草稿行锁串行化；同一账户多人同时发布时，后到者拿到 revision 冲突，需要重新载入。没有自动重试或合并，这是有意的安全选择。
14. **编辑器静态资源部署**：SPA 构建产物不是 cargo 构建的一部分；部署必须包含 `dist/`，否则 `/workflows/editor/` 503。CI 需要同时构建 Rust 和前端；本地开发者可以用 Vite dev server。若希望单二进制自包含，后续可改为嵌入构建产物，但会增加构建耦合。
15. **title 重命名与版本**：标题不属于版本，重命名不会让旧版本显示旧标题。若审计需要“发布时的标题快照”，需要在版本快照中增加 title 字段；本期不做。
