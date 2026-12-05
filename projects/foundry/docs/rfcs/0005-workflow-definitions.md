# RFC 0005：Workflow 定义、版本与可视化编辑器

- 状态：Draft，设计待评审
- 日期：2026-11-04
- 关联：[ADR 0001 Rust workspace 与六边形架构](../adr/0001-rust-workspace-and-hexagonal-architecture.md)、[ADR 0002 控制平面形态](../adr/0002-control-plane-form.md)、[ADR 0003 Git 存内容，Postgres 存状态](../adr/0003-git-content-postgres-state.md)、[ADR 0006 项目隔离](../adr/0006-project-isolation.md)、[RFC 0003 Task Workflow 模型](0003-task-workflow-model.md)、[RFC 0004 持久事件总线](0004-durable-event-bus.md)
- 取代：本 RFC 取代 [RFC 0003](0003-task-workflow-model.md) 中关于“workflow 定义首期只能是受信任的 Rust 代码”、首期不支持声明式 DSL/可视化编辑、workflow 只按 id 注册、Task 只存 workflow id 的部分；Task 的 `state`/`stage`/role/actor/input/effect 边界、事件总线、调度器、取消策略保持不变。

## 0. 结论

Foundry 的 workflow 从“启动时注册的 Rust 代码”升级为**可版本化、可可视化编辑的声明式状态机定义**。流程图是定义的一种展示和编辑界面，不是另一份真相。

核心决定：

1. **AST 是唯一真相**。workflow 定义是一份有类型的 JSON 文档，由受信任的解释器执行；流程图由 AST 派生，编辑流程图最终修改的是 AST。没有“流程图导出脚本”或“脚本同步到流程图”的双向同步。
2. **以 stage 为基本单元**。转移、子 Task 终止分支、创建时的初始化动作都定义在 stage 内部；`active_roles` 是 stage 的属性。一个 Task 同时只有一个当前 stage。
3. **定义归属只有两级：平台和账户**。不存在项目级 workflow。平台流程是全局目录；账户流程属于账户、默认私有，其他账户不可见、不可用。
4. **workflow id 全局唯一且不可变**。标题允许重复；id 不允许覆盖、遮蔽或复用。平台内置流程保留现有 9 个 id。
5. **版本是定义上的独立字段**。每次发布产生一个新版本；已发布版本不可变；定义不删除，只增加版本。Task 在创建时固定 `(workflow id, workflow version)`。
6. **项目创建必须选择根流程**。候选是“有已发布版本的平台流程”加“创建者账户下有已发布版本的账户流程”；控制台默认选中平台 `project`。项目与 Root Task 在同一事务创建，没有 Provisioning 状态。
7. **Root Task 一旦创建就固定根流程版本**；之后再发布新版本不影响它。子 Task 在创建时固定“当时对定义所有者可见的最新已发布版本”，因此子流程可以逐步升级，而 Root 保持稳定。
8. **引用作用域**：平台定义只能引用平台 id；账户定义可以引用平台 id 和同账户的 id；跨账户引用在发布时拒绝。运行时的子流程解析使用“父定义所有者”的作用域。
9. **账户流程私有**：只有所有者账户和平台管理员可见；管理员只读，不修改他人的账户流程。平台流程对所有已认证账户可见，普通用户只读，平台管理员可编辑和发布。
10. **只允许人类账户编写定义**。Agent 账户不能创建、修改、发布或复制 workflow 定义；RFC 0003 中“PM 智能体不能创建/修改流程定义”的约束继续成立。
11. **从平台复制是创建账户流程的一种方式**：生成新的账户 workflow id，把某个平台已发布版本和布局复制为初始草稿；复制后与原流程完全独立，不跟随平台更新。
12. **定义语言只暴露必要能力**：触发只有 `created`、`input`、`child_terminal`；效果只有 `set_state`、`to`、`create_child`、`complete`。`actor_bound` 和 `dispatch_requested` 不作为可编写触发：前者由 `active_roles` 隐式激活，后者只是平台调度唤醒。没有定时器、外部事件、任意函数、I/O 或循环。
13. **本期不支持 per-actor `work` 指令**。定义只能通过 stage 的 `active_roles` 批量激活角色成员，生成的 active actor 一律 `work = null`；没有定义语言、API 或编辑器入口写入 `work`。
14. **草稿是每个定义共享的一份**，带 revision 和幂等保存 id；自动保存、显式发布、冲突不自动合并。已发布版本不可变，布局是独立的展示元数据，采用 last-write-wins。
15. **可视化编辑器是独立的 SPA**，使用 React + TypeScript + React Flow + dagre，构建为静态资源挂在 `/workflows/editor/`；控制台其余部分继续服务端渲染、不引入 JavaScript。

## 1. 目标与非目标

### 1.1 目标

- 让 workflow 可编程、可测试、可审计，同时让人类可以用流程图观察和编辑它。
- 把流程定义从“发版才能改的代码”变成“平台目录 + 账户私有定义 + 不可变版本”。
- 保留 RFC 0003 的运行时边界：workflow 只能修改自己 Task 的 `state`/`stage`/active actors，只能创建子 Task，不能修改其他 Task。
- 让项目创建一步完成，并且项目根流程的选择是显式的、可审计的。
- 让已发布定义的行为可重现：Task 固定版本，旧版本永远可读；不存在“同一个 workflow id 的行为悄悄变化”。
- 让定义编辑足够安全：AST 是纯数据，解释器是纯函数，不允许任意代码、I/O、网络或随机数。
- 在不把控制台改成 SPA 的前提下，提供流畅的图形编辑体验。

### 1.2 非目标

- 不实现通用脚本语言（JavaScript、Lua、WASM、表达式内嵌代码等）；AST 不是图灵完备语言。
- 不实现项目级 workflow、项目覆盖、同 id 覆盖或流程继承。
- 不实现账户间共享、公开市场、流程转让或跨账户引用。
- 不实现 per-actor `work` 指令、会签/阈值聚合；这些仍按 RFC 0003 的边界处理。
- 不实现实时多人协作、自动合并、分支草稿；同一时刻只有一份共享草稿。
- 不实现定时器、SLA、超时升级、取消；这些需要独立设计，不能塞进 AST。
- 不实现定义删除、版本删除、版本回滚 API。回滚只能通过“把旧内容放进草稿并发布为新版本”完成。
- 不实现在线仿真/回放；本期用解释器单元测试和端到端测试保证行为。
- 不把控制台改造成 SPA；只有流程编辑器是 SPA。
- 不用可视化编辑器替代 Git 中的代码编辑；ADR 0002 的“不做代码编辑器”仍然成立，本编辑器只编辑结构化流程定义。

## 2. 术语与不变量

| 术语 | 含义 |
|---|---|
| workflow definition | 一份有 id、所有者、标题和版本序列的流程定义。 |
| workflow version | 定义的一次不可变发布快照，包含完整的 AST。 |
| workflow draft | 每个定义共享的一份可编辑工作副本；有 revision，没有分支。 |
| publish | 把当前草稿固化为下一个版本；发布前必须通过完整校验。 |
| platform workflow | 所有账户可见的流程；9 个内置流程加平台管理员创建的全局流程。 |
| account workflow | 属于某个账户的私有流程；只有所有者账户和平台管理员可见。 |
| root workflow | 项目创建时选择的流程，用于创建 Root Task。 |
| workflow version pin | Task 创建时固定的 `(workflow id, workflow version)`；之后不可变。 |
| AST | 定义语言的数据结构：roles、initial stage、stages、transitions、guards、actions。 |
| stage | 定义中的一个阶段；包含 `active_roles`、输入转移、子 Task 终止分支和（仅初始 stage）创建动作。 |
| active_roles | stage 声明的“进入该 stage 后应激活哪些角色”的列表；不是具体账户。 |
| transition | stage 内由某个触发匹配后执行的一组动作。 |
| guard | 纯表达式，决定一个 transition 是否匹配。 |
| action / effect | 定义中的动作（`to`、`create_child`、`complete`、`set_state`）及其对应的运行时效果。 |
| title template | 支持字面量和有限插值的子 Task 标题模板。 |
| layout | 流程图节点的位置等展示元数据；不是定义语义，不进入发布版本。 |
| editor SPA | `/workflows/editor/` 下的 React 应用；只负责查看和编辑定义。 |

不变量：

1. 每个 Task 在创建时固定 `(workflow id, workflow version)`；此后该 Task 的解释、视图和审计都使用这个版本。Task 的 workflow id 不可变。
2. 每个 workflow id 全局唯一且不可变；标题可重复。不存在覆盖、别名或同 id 的第二个定义。
3. 已发布版本不可变。定义不删除，版本不删除；变化只能产生新版本。
4. 版本号在定义内独立递增，从 1 开始；不跨定义共享。
5. 平台定义只能引用平台 workflow id；账户定义只能引用平台 id 和同一账户的 id；跨账户引用在发布时拒绝。
6. 账户流程只对所有者账户和平台管理员可见；其他账户既不能读取，也不能把它选为项目根流程或子流程。
7. 只有人类账户能创建、修改、发布、复制定义；Agent 账户只能读取可见的已发布定义。
8. AST 是唯一真相；流程图、阶段卡片和边都是 AST 的投影，不能独立存在。
9. 不存在项目级 workflow；`workflow_definitions` 没有 `project_id`；项目只通过 Root Task 选择并固定一个根流程版本。
10. 项目创建必须显式选择根流程，并且项目行、Root Task 行、Root Task 的 `TaskCreated` 事件在同一事务中写入；没有 Provisioning 状态。
11. Root Task 固定创建时的根流程版本；后续发布不改变它。子 Task 固定创建时对“定义所有者作用域”可见的最新已发布版本。
12. 解释器是确定性的纯函数：相同定义、Task 快照、角色成员、active actors、依赖、子 Task 和触发事件产生相同效果；解释器不读时钟、不做 I/O、不使用随机数。
13. active actor 由“当前 stage 的 `active_roles` + 已绑定角色成员”派生；定义不能直接指定账户，也不能指定 per-actor `work`。
14. 已发布定义不能执行任意代码；guard、title template 和 action 都是有界、静态类型检查的受限语言。
15. 每个定义最多一份草稿；草稿保存和发布使用 revision 做乐观并发控制；冲突不自动合并。
16. 布局是展示元数据，独立于草稿内容和发布版本，采用 last-write-wins；布局变化不产生新版本。

## 3. 定义归属、可见性与版本

### 3.1 平台流程与账户流程

| | 平台流程 | 账户流程 |
|---|---|---|
| 所有者 | 平台（`owner_account_id = null`） | 一个账户（`owner_account_id = account.id`） |
| 来源 | 9 个内置流程 + 平台管理员创建 | 账户所有者创建，或从平台复制 |
| 可见性 | 已发布版本对所有已认证账户可见；未发布定义仅管理员可见 | 所有者账户和平台管理员可见；其他账户不可见 |
| 普通用户权限 | 只读 | 所有者可读、编辑、发布 |
| 平台管理员权限 | 可读、可编辑、可发布 | 可读；不可编辑、不可发布 |
| 项目根流程候选 | 有已发布版本的平台流程 | 创建者账户下有已发布版本的流程 |
| 子流程引用 | 只能引用平台流程 | 可以引用平台流程和同账户流程 |
| 删除 | 不删除 | 不删除 |

“平台管理员”指 `AccountRole::Admin` 的人类账户。“所有者账户”就是 `owner_account_id` 指向的账户；不存在额外的 workflow 成员表或共享表。

账户流程是**私有**的：其他账户看不到它的标题、版本、草稿或布局，也无法在项目创建、API 或运行时解析中使用它。平台流程是唯一的共享目录。

私有性约束的是定义目录、版本、草稿和布局，不是运行中的 Task 视图。账户流程被用作某个项目的根流程或在项目内创建子 Task 时，项目成员可以通过 Task 视图看到该流程的运行时投影（workflow id、stage key、角色声明、允许输入）；看不到定义 body、版本历史和草稿。这是运行共享项目所必需的最小暴露；如果要求连运行时投影也不可见，就不能把账户流程用于共享项目，而本期明确不引入项目级流程。

### 3.2 没有项目级 workflow，也没有覆盖

- `workflow_definitions` 没有 `project_id`；workflow 不隶属于项目。
- 项目创建只“选择”一个根流程并固定版本，不复制、不覆盖、不派生项目级流程。
- 不允许账户流程使用与平台流程相同的 id；不允许任何定义遮蔽另一个定义。id 由服务端生成或由内置目录保留。
- 需要项目专属流程时，创建一个账户流程，再在项目创建时选择它；它不是“项目流程”，而是“该项目使用的账户流程”。

### 3.3 id、标题和版本

- **id**：
  - 9 个内置流程保留现有 id：`project`、`goal_clarification`、`requirements_discovery`、`requirements_analysis`、`architecture_design`、`roadmap`、`iteration`、`release`、`project_review`。
  - 新建的平台或账户流程使用服务端生成的 `wf_<uuidv7>` 形式，id 不透明、不回收、不允许用户修改。
  - id 是全局主键；标题不是。
- **title**：
  - 用户可读名称，允许重复，最长 200 字符。
  - 标题是定义元数据，不属于版本语义；重命名不产生新版本，不影响已固定版本的 Task。
  - 重命名是显式操作并写入审计事件；并发重命名采用 last-write-wins。
- **version**：
  - 整数，定义内从 1 开始递增；每次发布 `max(version) + 1`。
  - 每个版本是完整 AST 快照；已发布版本不可变。
  - 版本之间没有继承、补丁或引用；旧版本永远可读。
  - 回滚不是 API：把旧版本内容放进草稿并发布，会产生一个内容相同或相近的新版本。
- **copy from platform**：
  - 生成新的账户 workflow id；新定义与源定义完全独立。
  - 初始草稿和布局复制自指定的平台已发布版本。
  - 之后平台流程发布新版本，不会传播到副本；副本发布也不影响平台流程。
  - 复制是逐字复制，**不重写引用**。如果源定义引用自身（`create_child.workflow`、`count_children` 或 guard 中的字符串），副本仍引用源定义；编辑器会把该引用显示为普通引用，作者需要手动改成新 id。不对 guard/title 中的字符串做语义重写，是为了避免复制过程意外改变条件文本。

### 3.4 可见性与权限矩阵

| 操作者 | 平台已发布 | 平台未发布 | 自己的账户流程 | 其他账户的流程 |
|---|---|---|---|---|
| 人类普通账户 | 读 | 不可见 | 读、编辑、发布、复制 | 不可见 |
| 人类平台管理员 | 读、编辑、发布 | 读、编辑、发布 | 读、编辑、发布 | 读；不可编辑/发布 |
| Agent 账户 | 读 | 不可见 | 不适用（Agent 不能拥有定义） | 不可见 |
| 项目创建 | 可选为根流程 | 不可选 | 可选为根流程 | 不可选 |

“读”包括读取定义元数据、版本列表、版本 AST、布局和草稿（草稿仅所有者和管理员）。API 对不可见对象统一返回 `404`，避免泄露账户流程是否存在。

### 3.5 账户停用与数据保留

- workflow 定义不随账户停用而删除；已发布版本永远保留。
- 账户停用后：该账户不能登录，不能继续编辑或发布；已有项目和 Task 继续按固定版本运行；其他账户不能使用它的流程；平台管理员仍可读取。
- 账户流程被用作 Root 流程的项目不受影响；运行时按定义所有者作用域解析其子流程，不依赖所有者登录。
- 如果未来需要硬删除账户，必须保留其 workflow 定义和版本的归属墓碑；本 RFC 不引入硬删除。

## 4. Workflow 定义语言

> **已失效（2026-12-04）**：本节的 signal + guard + actions 语言已被 [RFC 0006](0006-workflow-variables.md)（operation 术语、`created` 可用于任意 stage）与 [RFC 0007](0007-workflow-script-syntax.md)（guard/action 改为文本脚本 `on`/`run`）取代。§11.2 的画布映射、§12 的发布校验、§15 的验收标准都按旧语言写成，同样以 0006/0007 为准；本节其余内容（归属、版本、可见性）仍然有效。

### 4.1 设计原则

1. **声明式**：定义是数据，不是脚本；解释器执行受限 AST。
2. **stage 中心**：一个 Task 只有一个当前 stage；转移、子 Task 分支和初始化动作都写在 stage 内。
3. **有限表达**：只暴露实现 workflow 所需的最小集合；没有任意函数、循环、I/O、变量赋值或模块。
4. **静态可检查**：类型、引用、顺序和效果约束在发布前校验；运行时仍保留防御性校验。
5. **效果边界不变**：AST 只能生成 RFC 0003 已有的效果，不能绕过 Task 运行时。
6. **可投影**：每个 stage、转移和完成动作都能稳定映射为流程图的节点和边；布局不影响语义。

### 4.2 顶层结构

```json
{
  "schema_version": 1,
  "roles": [],
  "initial_stage": "work",
  "stages": []
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `schema_version` | 是 | 本期固定为 `1`；未知版本拒绝。 |
| `roles` | 否，默认 `[]` | 工作流声明的角色。 |
| `initial_stage` | 草稿可空，发布必填 | 初始 stage 的 key；必须是 `stages` 中的一项。 |
| `stages` | 是 | stage 列表；发布时至少一个。 |

限制：AST 序列化后不超过 1 MiB；最多 200 个 stage、50 个 role、500 条转移；guard 嵌套深度不超过 20；标题模板不超过 500 字符。超限在保存或发布时拒绝。

### 4.3 角色

```json
{
  "key": "reviewer",
  "kind": "human",
  "min_actors": 0,
  "max_actors": null
}
```

| 字段 | 说明 |
|---|---|
| `key` | role 标识，匹配 `[a-z][a-z0-9_]*`，定义内唯一。 |
| `kind` | `human` / `agent` / `any`；绑定角色成员时校验。 |
| `min_actors` | 期望的最少成员数；供 PM/界面提示，不阻断运行时激活。 |
| `max_actors` | 最多成员数；`null` 表示不限；绑定和激活时校验。 |

角色 key 在定义内唯一；stage 的 `active_roles` 和 guard/title 中的引用都使用 key。

### 4.4 Stage

```json
{
  "key": "work",
  "active_roles": ["clarifier"],
  "created": [],
  "inputs": [],
  "child_terminal": []
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `key` | 是 | stage 标识，匹配 `[a-z][a-z0-9_]*`，定义内唯一。 |
| `active_roles` | 否，默认 `[]` | 进入该 stage 后激活的角色；必须是已声明 role，且不重复。 |
| `created` | 否，默认 `[]` | Task 创建时的初始化动作；只允许出现在初始 stage。 |
| `inputs` | 否，默认 `[]` | 输入转移列表；同一个 signal 可以有多条，按顺序匹配。 |
| `child_terminal` | 否，默认 `[]` | 子 Task 终止分支列表；按顺序匹配。 |

进入 stage（`created` 或 `to`）时，运行时把该 stage 的 `active_roles` 作为当前激活角色集合；所有绑定到这些角色的账户成为 active actors。`active_roles = []` 会清空 active actors。

`created` 在非初始 stage 出现且非空是校验错误；编辑器中只在初始 stage 展示创建动作。

### 4.5 触发与可编写性

| 触发 | 来源 | 是否可编写 | 语义 |
|---|---|---|---|
| `created` | `TaskCreated` | 仅初始 stage | 进入初始 stage 后执行初始化动作。 |
| `input` | `InputReceived` | 是 | 当前 stage 的输入转移。 |
| `child_terminal` | `ChildTerminal` | 是 | 当前 stage 的子 Task 终止分支。 |
| `actor_bound` | `ActorBound` | 否 | 如果绑定的 role 在当前 stage 的 `active_roles` 中，重新计算 active actors。 |
| `dispatch_requested` | 调度器 | 否 | 平台唤醒；本期定义没有对应动作，事件仍被消费和记录。 |

`actor_bound` 不开放给定义，是因为“stage 进入时激活哪些角色”已经由 `active_roles` 完整表达；如果允许脚本单独处理绑定事件，就会重新引入 per-actor 激活逻辑和 `work` 语义，而本期不需要。`dispatch_requested` 是平台调度设施，不是业务触发；workflow 的开始仍由授权输入或 `created` 动作决定。

没有定时器、webhook、外部消息、失败重试事件或取消事件；需要这些时必须先扩展平台事件模型，不能伪装成 input。

### 4.6 输入转移

```json
{
  "signal": "completed",
  "when": {
    "==": [{"field": "task.state"}, "in_progress"]
  },
  "actions": [
    {"to": "awaiting_acceptance"}
  ]
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `signal` | 是 | 纯信号名，匹配 `[a-z][a-z0-9_]*`；不带业务内容。 |
| `when` | 否 | guard；省略表示无条件匹配。 |
| `actions` | 否，默认 `[]` | 匹配后执行的动作；空列表表示“只接受信号，不改变 stage”。 |

规则：

1. 一个 stage 的 `inputs` 中出现的所有 signal 构成“该 stage 声明的信号集合”。发送未声明的 signal 返回 `InvalidSignal`。
2. 发送者必须是当前 active actor；授权只要求“该 actor 在当前 stage 的 `active_roles` 中”，不区分具体 signal。v1 不支持 per-signal 角色。
3. 已声明且已授权的输入被接受后，按事件到达前的 Task 快照顺序匹配 `inputs`；匹配确定后、执行 actions 前，如果 Task 是 `Pending`，产生 `SetState(InProgress)`。
4. 第一个 `when` 为真（或没有 `when`）的转移生效；同一 signal 的后续转移不再评估。
5. 如果 signal 已声明、已授权，但所有 guard 都为假，则输入被接受但无进一步效果：输入事件保留在历史中，`state`/`stage` 不变（`Pending` 的启动效果除外）。
6. 同 signal 的无条件转移必须排在所有带 guard 的同 signal 转移之后，否则后面的转移不可达，属于校验错误。
7. `when` 只能使用 `task.state` 和 `count_children(...)`；不能使用 `trigger.child.*`。

### 4.7 子 Task 终止转移

```json
{
  "when": {
    "all": [
      {"==": [{"field": "trigger.child.workflow"}, "goal_clarification"]},
      {"==": [{"field": "trigger.child.result"}, "approved"]}
    ]
  },
  "actions": [
    {"to": "requirements_discovery"},
    {"create_child": {"workflow": "requirements_discovery", "title": "Discover initial requirements"}}
  ]
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `when` | 否 | guard；省略表示匹配任何子 Task 终止。 |
| `actions` | 否，默认 `[]` | 匹配后执行的动作。 |

规则：

1. 只评估当前 stage 的 `child_terminal` 列表；第一个匹配的条目生效。
2. 没有匹配条目时，事件仍被记录，但不产生效果。
3. 无条件的条目必须排在所有带 guard 的条目之后。
4. `when` 可以使用 `task.state`、`trigger.child.workflow`、`trigger.child.result`、`count_children(...)`。
5. 子 Task 的版本不参与匹配；父流程只看到 child workflow id 和结果标签。

### 4.8 动作与效果

| 动作 | 允许的触发 | 运行时效果 | 约束 |
|---|---|---|---|
| `{"set_state": "in_progress"}` | 仅 `created` | `SetState(InProgress)` | 至多一次；只允许 `in_progress`；用于 Root 等需要显式启动的流程。 |
| `{"to": "stage_key"}` | `input`、`child_terminal` | `SetStage(target)` + `SetActiveActors(target.active_roles)` | 至多一次；target 必须存在且不等于当前 stage；不能与 `complete` 同时出现；不能在 `created` 中出现。 |
| `{"create_child": {"workflow": "id", "title": "template"}}` | 任意 | `CreateChild { workflow, title, dependencies: [] }` | 可多次；目标必须可解析；title 是合法模板；不能与 `complete` 同时出现。 |
| `{"complete": {"result": "approved"}}` | 任意 | `Complete { result }` | 至多一次；必须是动作列表最后一项；`result` 可省略。 |

规则：

1. **`Complete` 最后**：`complete` 之后不能再有修改性动作；运行时仍会强制校验。
2. **`to` 取代 `set_stage`**：stage 的进入和 active actor 激活是一个原子语义；定义不能单独设置 stage 或 active actors。
3. **`active_roles` 取代 `set_active_actors`**：定义不能指定具体账户，也不能指定 `work`。运行时按当前 stage 的角色成员派生 active actors。
4. **`set_state` 只用于启动**：`Pending → InProgress` 也可以由被接受的 input 隐式触发；`set_state` 只用于没有输入、需要在 `created` 时启动的流程（例如 `project`）。不允许设置 `Pending` 或 `Completed`；`Completed` 只能由 `complete` 产生。
5. **`create_child` 不带依赖**：本期 AST 不提供子 Task 依赖表达式。运行时效果仍支持 `dependencies`，但定义语言固定传空列表。没有内置流程需要由定义创建带依赖的子 Task；如果将来需要，必须增加“同一事件中先前创建的子 Task 引用”语法，不能凭空使用运行时 Task id。
6. **没有 `emit_event`**：定义不能写任意事件；运行时按效果生成审计事件。
7. **没有 `work`**：定义没有 per-actor 工作说明字段。
8. **没有变量和循环**：同一动作列表内不能引用前面动作的结果；`count_children` 读取的是触发事件发生前的子 Task 快照。

### 4.9 Guard 表达式

Guard 是纯表达式，JSON 形式如下：

```json
{
  "all": [
    {"==": [{"field": "task.state"}, "in_progress"]},
    {"not": {"==": [{"field": "trigger.child.result"}, "failed"]}}
  ]
}
```

语法：

| 形式 | 含义 |
|---|---|
| `{"all": [expr, ...]}` | 全部为真；空数组为真。 |
| `{"any": [expr, ...]}` | 任一为真；空数组为假。 |
| `{"not": expr}` | 取反。 |
| `{"==": [left, right]}` | 相等。 |
| `{"!=": [left, right]}` | 不等。 |
| `{"in": [left, [literal, ...]]}` | left 属于字面量列表。 |
| `{"not_in": [left, [literal, ...]]}` | left 不属于字面量列表。 |
| `{"field": "task.state"}` | 读取字段。 |
| `{"count_children": "workflow_id"}` | 当前 Task 的直接子 Task 中，workflow id 等于参数的数量；返回整数。 |
| `"literal"` / `123` / `true` / `false` / `null` | 字面量。 |

字段：

| 字段 | 类型 | 可用触发 |
|---|---|---|
| `task.state` | `pending` / `in_progress` / `completed` | 全部 |
| `trigger.child.workflow` | string | `child_terminal` |
| `trigger.child.result` | string 或 null | `child_terminal` |

类型规则：

- `==` / `!=` 两侧类型必须相同，或其中一侧是 `null`。
- `in` / `not_in` 的右侧必须是同类型字面量数组；`null` 与任何列表成员都不相等，`null in [...]` 为假，`null not_in [...]` 为真。
- `all` / `any` 的元素必须是 bool；`not` 的操作数必须是 bool。
- Guard 读取触发事件到达前的 Task 快照；同一事件内的 `SetState`/`SetStage` 效果不会改变本次 guard 的输入。
- `count_children` 返回 int，只能与 int 比较或作为整数表达式使用；它的参数与 `create_child.workflow` 使用同一套作用域/已发布校验，自身引用除外。
- 未知字段、未知操作符、类型不匹配、在错误触发中使用 `trigger.child.*` 都是发布校验错误。

限制：

- 没有算术比较（`<`、`>`）、字符串函数、正则、成员访问、变量、用户函数。
- 没有 I/O、时间、随机数、环境读取。
- `all`/`any` 可以短路；表达式必须无副作用。
- `count_children` 统计的是直接子 Task，不递归；参数是 workflow id 字符串，按 §6.2 校验作用域和已发布版本（自身引用除外）。

### 4.10 Title 模板

```json
"Iteration {count_children('iteration') + 1}"
```

语法：

- 字面量文本 + `{expr}` 插值。
- `{{` / `}}` 表示字面量花括号。
- `expr` 支持：
  - 字符串字段：`task.title`、`trigger.child.workflow`、`trigger.child.result`；
  - 整数表达式：`count_children('workflow_id')`，可加整数字面量，例如 `count_children('iteration') + 1`。
- 字符串字段为 `null` 时插值为空字符串。
- 字符串字段的可用触发与 guard 相同：`trigger.child.*` 只在 `child_terminal` 动作中可用，`task.title` 在所有触发中可用。
- 模板必须能静态确定类型；未知字段、未知函数或对字符串做加法是发布校验错误。
- 生成后的标题必须非空且不超过 200 字符；运行时生成失败视为 workflow 错误（发布校验应提前排除）。

模板只用于 `create_child` 的标题，不参与 guard，不读取依赖或子 Task 标题。

### 4.11 完整示例

#### goal_clarification

```json
{
  "schema_version": 1,
  "roles": [
    {"key": "clarifier", "kind": "any", "min_actors": 1, "max_actors": null},
    {"key": "acceptor", "kind": "any", "min_actors": 1, "max_actors": null}
  ],
  "initial_stage": "work",
  "stages": [
    {
      "key": "work",
      "active_roles": ["clarifier"],
      "inputs": [
        {"signal": "started", "actions": []},
        {"signal": "completed", "actions": [{"to": "awaiting_acceptance"}]}
      ]
    },
    {
      "key": "awaiting_acceptance",
      "active_roles": ["acceptor"],
      "inputs": [
        {"signal": "approved", "actions": [{"complete": {"result": "approved"}}]},
        {"signal": "rejected", "actions": [{"to": "work"}]}
      ]
    }
  ]
}
```

#### iteration

```json
{
  "schema_version": 1,
  "roles": [
    {"key": "planner", "kind": "any", "min_actors": 1, "max_actors": null},
    {"key": "implementer", "kind": "any", "min_actors": 1, "max_actors": null},
    {"key": "reviewer", "kind": "any", "min_actors": 0, "max_actors": null},
    {"key": "acceptor", "kind": "any", "min_actors": 1, "max_actors": null}
  ],
  "initial_stage": "planning",
  "stages": [
    {
      "key": "planning",
      "active_roles": ["planner"],
      "inputs": [
        {"signal": "started", "actions": []},
        {"signal": "plan_ready", "actions": [{"to": "implementation"}]}
      ]
    },
    {
      "key": "implementation",
      "active_roles": ["implementer"],
      "inputs": [
        {"signal": "started", "actions": []},
        {"signal": "implementation_complete", "actions": [{"to": "review"}]}
      ]
    },
    {
      "key": "review",
      "active_roles": ["reviewer"],
      "inputs": [
        {"signal": "review_approved", "actions": [{"to": "acceptance"}]},
        {"signal": "changes_requested", "actions": [{"to": "implementation"}]}
      ]
    },
    {
      "key": "acceptance",
      "active_roles": ["acceptor"],
      "inputs": [
        {"signal": "approved", "actions": [{"complete": {"result": "approved"}}]},
        {"signal": "rejected", "actions": [{"to": "implementation"}]}
      ]
    }
  ]
}
```

#### project（节选）

`project` 的每个 stage 都没有 `active_roles`，也不接受输入；它只创建生命周期子 Task 并根据子 Task 终止事件推进。下面是 `goal`、`iteration` 和 `attention_required` 三个 stage，其余中间 stage 结构相同。

```json
{
  "schema_version": 1,
  "roles": [],
  "initial_stage": "goal",
  "stages": [
    {
      "key": "goal",
      "active_roles": [],
      "created": [
        {"set_state": "in_progress"},
        {"create_child": {"workflow": "goal_clarification", "title": "Clarify project goals"}}
      ],
      "child_terminal": [
        {
          "when": {
            "all": [
              {"==": [{"field": "trigger.child.workflow"}, "goal_clarification"]},
              {"==": [{"field": "trigger.child.result"}, "approved"]}
            ]
          },
          "actions": [
            {"to": "requirements_discovery"},
            {"create_child": {"workflow": "requirements_discovery", "title": "Discover initial requirements"}}
          ]
        },
        {
          "when": {"in": [{"field": "trigger.child.result"}, ["failed", "infeasible", "obsolete"]]},
          "actions": [{"to": "attention_required"}]
        }
      ]
    },
    {
      "key": "iteration",
      "active_roles": [],
      "child_terminal": [
        {
          "when": {
            "all": [
              {"==": [{"field": "trigger.child.workflow"}, "iteration"]},
              {"==": [{"field": "trigger.child.result"}, "approved"]}
            ]
          },
          "actions": [
            {"create_child": {"workflow": "iteration", "title": "Iteration {count_children('iteration') + 1}"}}
          ]
        },
        {
          "when": {"in": [{"field": "trigger.child.result"}, ["failed", "infeasible", "obsolete"]]},
          "actions": [{"to": "attention_required"}]
        }
      ]
    },
    {
      "key": "attention_required",
      "active_roles": []
    }
  ]
}
```

`project` 的完整 stage 序列是：`goal` → `requirements_discovery` → `requirements_analysis` → `architecture` → `roadmap` → `iteration`；每个中间 stage 匹配对应子流程的 `approved` 并创建下一个子 Task，同时在最后放一条失败分支转入 `attention_required`。`iteration` stage 在每次迭代 `approved` 后只创建下一个迭代子 Task，不改变 stage；`attention_required` 是刻意保留的等待升级 stage，没有出口。

## 5. 运行时语义

### 5.1 加载固定版本

`tasks` 保存 `workflow`（定义 id）和 `workflow_version`（版本号）。dispatcher 在处理该 Task 的触发事件时按 `(workflow, workflow_version)` 加载 AST，并使用该版本解释；不会读取最新版本。

已发布版本不可变，因此进程内可以按 `(workflow, version)` 缓存 AST，且不需要失效。定义元数据、草稿和最新版本指针可以变化，但固定版本的执行不受影响。

Task 视图中的 `stage`、`role_specs`、`allowed_inputs` 都来自固定版本；如果旧版本的 stage 已从最新版本删除，旧 Task 仍能正确显示和运行。

### 5.2 `created`

处理 `TaskCreated` 时：

1. 如果 Task 已终止，直接 no-op（沿用现有运行时）。
2. 设置 `stage = initial_stage`，并按该 stage 的 `active_roles` 计算 active actors。
3. 按顺序执行初始 stage 的 `created` 动作。
4. `created` 动作可以包含 `set_state`、`create_child`、`complete`；不能包含 `to`。

`set_state` 用于 Root 等“没有外部输入也要开始”的流程。普通工作流程通常在初始 stage 声明 `started`，由 input 隐式启动；也可以完全省略 `set_state`，让 Task 保持 `Pending` 直到有合法输入。

`created` 中的 `create_child` 与 `complete` 不能同时出现：运行时 `Complete` 要求所有直接子 Task 已 `Completed`，同一事件刚创建的子 Task 不可能满足。该组合在校验阶段就拒绝。

### 5.3 `actor_bound`

`ActorBound` 不作为可编写触发，但运行时仍处理：

1. 校验 role 存在（沿用现有运行时）。
2. 如果该 role 在当前 stage 的 `active_roles` 中，重新计算当前 stage 的 active actors：所有绑定到 `active_roles` 中任意角色的账户都成为 active actor。
3. 如果该 role 不在当前 stage 的 `active_roles` 中，不产生 active actor 变化；等进入包含该 role 的 stage 时再激活。
4. 计算结果是全量替换，不是增量追加；同一 role 的多个成员都会激活（受 `max_actors` 约束）。

这复刻了现有 `TableWorkflow` 的 `ActorBound` 行为，同时把“哪些角色在当前 stage 活跃”变成 stage 的声明属性。

### 5.4 `input`

1. 校验发送者是当前 active actor。没有 active actor 时，任何输入都未授权。
2. 在固定版本的当前 stage 中查找 `signal` 对应的 `inputs`。没有声明则返回 `InvalidSignal`（400）。
3. 已声明且已授权的输入被接受：
   - 按事件到达前的 Task 快照，按顺序评估同 signal 的转移；
   - 确定第一个匹配的转移（可能没有）；
   - 如果 Task 是 `Pending`，先产生 `SetState(InProgress)`；
   - 执行匹配转移的 actions；
   - 没有匹配则只保留输入事件和启动效果，不改变 `stage`/active actors。
4. 输入处理保持 RFC 0003 的幂等、串行化和审计规则；本 RFC 不改变 `task_inputs` 或 consumer 游标。

授权粒度是 stage 级，不是 signal 级：只要 actor 在当前 stage 的 `active_roles` 中，就可以发送该 stage 声明的任意 signal。9 个内置流程的 stage 角色与 signal 角色本来就一致，因此行为不变。需要更细粒度授权时，应拆成不同 stage，或在后续版本显式增加 per-signal 角色；本期不引入。

### 5.5 `child_terminal`

1. 只评估当前 stage 的 `child_terminal` 列表；第一个匹配的条目执行 actions。
2. 没有匹配条目时，事件仍进入 Task 操作历史，但不产生效果。
3. 父流程不能读取子 Task 的中间状态或内容；匹配字段只有子 workflow id 和终止 `result`。
4. 运行时 `Complete` 仍要求所有直接子 Task 已 `Completed`；本 RFC 不引入终止级联。

stage-local 匹配是有意的：子 Task 终止分支只应该在“创建它或等待它”的 stage 生效，避免一个迟到的旧子 Task 事件把流程拉回其他阶段。

### 5.6 `dispatch_requested`

调度器仍会向 `Ready` Task 追加 `DispatchRequested`，dispatcher 仍会消费并记录该事件。但本期的定义语言没有可编写的 `dispatch_requested` 动作；它对固定版本的 workflow 解释是 no-op。

workflow 的启动路径是：

- Root/无输入流程：`created` 中的 `set_state`；
- 普通流程：当前 stage 声明的、由 active actor 发送的 input（通常是 `started`）。

`dispatch_requested` 不携带业务内容，不能替代 input，也不能用来实现定时器。

### 5.7 效果应用

解释器输出 RFC 0003 的效果：

| 定义动作 | 效果 |
|---|---|
| `set_state` | `SetState(InProgress)` |
| `to` | `SetStage(target)`，随后 `SetActiveActors(按 target.active_roles 计算)` |
| `create_child` | `CreateChild { workflow, title, dependencies: [] }` |
| `complete` | `Complete { result }` |

运行时继续执行现有校验：

- `SetState` 只允许 `Pending → InProgress`；依赖未全部 `Completed` 时拒绝。
- `SetStage` 校验 stage 存在；同 stage 不产生变化。
- `SetActiveActors` 校验 role、账户绑定、重复和 `max_actors`；每个 active actor 的 `work` 为 `None`。
- `CreateChild` 在同一事务中创建子 Task 和 `TaskCreated` 事件；子 Task 的版本在插入时解析并固定。
- `Complete` 必须是最后一个修改性效果；校验依赖和直接子 Task；原子设置 `state`/`result`/`completed_at`、冻结 stage、清空 active actors，并向父 Task 追加 `ChildTerminal`。

解释器不直接写数据库；它只填充 `WorkflowContext` 的效果缓冲区，由现有 dispatcher 在 Task 行锁和事务中应用。

### 5.8 确定性与错误

- 解释器只读取固定版本 AST、Task 快照、角色成员、依赖、子 Task 和当前触发事件；不读时间、环境、网络或随机数。
- `count_children` 和 title template 使用触发事件发生前的子 Task 快照；同一事件内更早的 `create_child` 效果不会改变本次快照。
- 校验期错误（未知引用、类型错误、非法动作组合）阻止发布；运行期错误（例如数据损坏导致子流程无法解析）使该触发事件处理失败，事件保留并按事件总线规则重试。发布校验应确保正常运行不会出现这类错误。
- 运行时仍保留防御性校验；不能因为发布校验通过就跳过 `Complete`、依赖和 active actor 的检查。

## 6. 作用域、引用与版本解析

### 6.1 引用作用域

`create_child.workflow` 使用 workflow id，不使用版本号。引用是否合法由“当前定义的所有者”决定：

| 当前定义 | 可引用 |
|---|---|
| 平台定义 | 平台定义 |
| 账户定义 | 平台定义 + 同一账户的定义 |

规则：

1. 跨账户引用一律拒绝，即使引用者能读取该定义（例如平台管理员）。
2. 定义可以引用自己；这用于 `iteration` 创建下一个 `iteration` 子 Task。自引用在首次发布时也允许，因为正在发布的版本将成为可解析的已发布版本。
3. 不允许引用只有草稿、没有已发布版本的定义。
4. 引用 target 时只校验 id 和可见性；版本在运行时解析。
5. 定义之间的相互引用（A → B，B → A）是允许的；Task 树是运行时按事件逐步展开的有限树，不需要静态环检测。定义作者对可能产生的深层递归负责；平台可以后续增加配额，而不是在本期引入图灵完备的递归限制。

### 6.2 发布时引用校验

发布一个版本时，对每个 `create_child.workflow` 以及 guard/title 中的 `count_children` 参数校验：

1. target 定义存在且对当前定义所有者可见。
2. 如果 target 不是当前定义自身，target 必须有至少一个已发布版本。
3. 平台定义不能引用账户定义。
4. 账户定义不能引用其他账户的定义。
5. target 的 id 匹配 `[a-z0-9_]+` 或服务端生成的 `wf_...` 形式。

当前定义自身总是允许：发布成功后它就会拥有正在发布的版本；首次发布的自引用不会因为“还没有已发布版本”被拒绝。也正因为非自身的 target 必须先有已发布版本，第一次发布不能形成互相引用的闭环：至少有一个定义要先发布一个不含该引用的版本；自引用是例外。

### 6.3 子 Task 版本解析

`create_child` 在运行时解析版本：

1. 找到父定义（当前 Task 固定的版本所属定义）及其所有者作用域。
2. 在该作用域内查找 target 的最新已发布版本。
3. 在创建子 Task 的同一事务中插入子 Task，固定 `(target id, resolved version)`。
4. 无法解析时该效果失败；发布校验应保证这不会发生。

父 Task 自身的固定版本不影响子 Task 版本。例子：

- `project` 固定 v1；`iteration` 平台定义已发布 v2。
- Root 在 v1 的 `iteration` stage 创建子 Task 时，按平台作用域解析 `iteration` 的最新已发布版本 v2；子 Iteration 固定 v2。
- 下一次迭代再创建时，如果 `iteration` 已发布 v3，则新子 Task 固定 v3；之前的 Iteration 仍是 v2。
- Root 仍然是 v1，不受影响。

这个规则让长期运行的 Root 保持稳定，同时允许叶子流程独立演进。

### 6.4 Root 版本固定

项目创建时解析根流程的最新已发布版本，并在同一事务中写入 Root Task。之后发布任何新版本都不会改变该项目的 Root Task 及其行为。已存在的项目不迁移版本；它们的 Root Task 继续使用创建时固定的版本。

## 7. 附录

§7–§16（持久化模型、项目创建与根流程、管理 API、草稿与自动保存、可视化编辑器、校验规则、与实现的关系、实施计划、验收标准与风险）已移入 [RFC 0005 附录：持久化、管理 API 与编辑器实现](0005-workflow-definitions-implementation.md)，节号保持不变。主文档只保留定义语言、运行时语义与版本解析。
