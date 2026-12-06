# 流程定义 AST v1

流程定义是一个 JSON AST，描述 Task 的 stage、变量、operation、event、转移和进入效果。AST 是唯一真相：流程图、版本 diff 和编辑器都是它的投影，不存在独立的图数据。解释器只能执行受控的脚本和效果，不能做任意 I/O。

完整设计见 [RFC 0006：Workflow 变量、Operation、Event 与转移](../rfcs/0006-workflow-variables.md)，脚本语法见 [RFC 0007：Workflow 脚本语法](../rfcs/0007-workflow-script-syntax.md)。本文是实现者查阅结构和语义的参考。

## 顶层结构

```json
{
  "schema_version": 1,
  "roles": [],
  "vars": {},
  "initial_stage": "work",
  "stages": []
}
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `schema_version` | `integer` | 当前只接受 `1` |
| `roles` | `RoleSpec[]` | 流程声明的角色；可以为空 |
| `vars` | `map<string, VarSpec>` | task 变量；跨 stage 保留 |
| `initial_stage` | `string \| null` | Task 创建时进入的 stage；必须是已声明的 stage |
| `stages` | `WorkflowStage[]` | stage 列表，`name` 在流程内唯一；`ended` 是保留名 |

未知字段会被拒绝（`deny_unknown_fields`），拼写错误不能静默生效。

## 角色

```json
{
  "name": "reviewer",
  "kind": "agent",
  "assignment": "design_baseline"
}
```

| 字段 | 说明 |
|---|---|
| `name` | 小写字母开头，只能包含小写字母、数字和下划线；同一流程内唯一 |
| `kind` | `human` / `agent` |
| `assignment` | 智能体角色填需要的 workflow；人类角色填需要的身份（例如 `arche_reviewer`） |

一个角色恰好绑定一个 actor。智能体角色由调度器按 `assignment:name` 分配 Agent；人类角色由拥有 `assignment` 身份的人类绑定。具体账户由 Task 的 actor 绑定决定，定义不能指定具体账户。

## Stage

```json
{
  "name": "review",
  "active_roles": ["reviewer"],
  "vars": {
    "approved": { "type": "actor_set", "display_name": "已批准" }
  },
  "operations": [],
  "events": [],
  "created": [],
  "transitions": [],
  "reject_to": "work",
  "retry_to": "work"
}
```

| 字段 | 说明 |
|---|---|
| `name` | stage 标识；小写字母开头，只能包含小写字母、数字和下划线。stage 没有显示名。 |
| `active_roles` | 进入 stage 时激活这些角色已绑定的 actor |
| `vars` | 本 stage 的变量；进入时按声明初始化，离开或重新进入时丢弃 |
| `operations` | 人类或智能体可以发起的操作 |
| `events` | 本 stage 监听哪些系统事件 |
| `created` | 每次进入本 stage 时执行的进入效果 |
| `transitions` | 触发器处理后按声明顺序求值的转移 |
| `reject_to` | 可选 stage 引用：平台级 `reject`（人类打回）从本 stage 发出时重入的 stage；缺省回到 `initial_stage`。必须是已声明的 stage |
| `retry_to` | 可选 stage 引用：`retry` 从本 stage 重入的 stage。失败 stage 用它声明「重试时回到哪一步」，必须是已声明的 stage，且不能指向失败 stage 自己（见下文「失败 stage」） |

除 `transitions[].to` 之外，`reject_to` 和 `retry_to` 也是 stage 引用：运行时用它们 `enter_stage`，
发布校验对未知目标报 `unknown_reject_stage` / `unknown_retry_stage`，可达性警告也把它们算作入边。

进入 stage 时，`active_roles` 中的所有角色会激活其当前已绑定的 actor。之后绑定新 actor 时，如果该 actor 的角色在当前 stage 的 `active_roles` 中，也会被激活；`ActorBound` 本身只刷新 active actors，不执行 action，也不求值 transition。

### 失败 stage

声明了 `retry_to`、且没有 `operations`、没有 `active_roles`、没有 `transitions` 的 stage 是**失败
stage**：进去就是这一轮的失败，`enter_stage` 在进入时把任务置为 `Failed`（平台 `failed` 操作、阶段出口
的失败结果同样走到这里）。它没有角色可激活、没有操作可发送、没有转移可求值，唯一的出口是平台命令
`retry`（重入本 stage 的 `retry_to`）和 `abandon`：

```json
{
  "name": "failed",
  "retry_to": "dispatch"
}
```

- `retry_to` 是这个形状的识别标志：没有 `retry_to` 的 stage 不是失败 stage——进入它不会把任务置为
  `Failed`，`retry` 也不会被提供。
- `retry_to` 不能指向「进入即失败」的 stage（含自指），否则重试会被这次进入吞掉、任务留在
  `Failed` 里没有新的出口；发布校验报 `retry_to_failure_stage`。两种写法都算：失败 stage 本身，和
  `created` 里带 `{"set_state": "failed"}` 的 stage（判据与运行时同一个 `fails_on_entry`）。
- 进入效果里的 `{"set_state": "failed"}` 也能让一次进入成为失败，两者不要混用。
- 反过来，一个既没有 `retry_to`、也没有 `active_roles`、`operations`、`events` 和 `transitions` 的
  stage 没有被任何手段标记成失败，进入后任务停在 `in_progress`：没有 operation 可发、没有 event 可等、
  没有 transition 可求值，平台 `failed` 因为没有 active actor 也不可用，只有平台命令 `accept` /
  `abandon` 能关闭它。长期驻留的父 stage 正是这种用法（内置 `maintenance_development` 与
  `autonomous_software_development` 的 `running` 创建 `triage` 子任务后就停在这里），所以发布只给
  `dead_end_stage` 警告，不是错误。

### 变量

```json
"vars": {
  "changes_requested": { "type": "bool", "display_name": "要求修改" },
  "attempts": { "type": "int", "display_name": "尝试次数", "initial": 0 }
}
```

变量有两个作用域：

- workflow 顶层的 `vars` 是 task 变量；Task 创建时初始化，跨 stage 保留（声明了 `reset_on_retry` 的在 `retry` 开始新一轮时回到初始值）。
- stage 的 `vars` 是 stage 变量；每次进入 stage（包括自转移）按声明重新初始化，离开后丢弃。

| 字段 | 说明 |
|---|---|
| `type` | `bool` / `string` / `int` / `actor_set` |
| `display_name` | 展示名；必填 |
| `initial` | 可选初始值；类型必须与 `type` 一致。`actor_set` 不能声明初始值 |
| `reset_on_retry` | 只对 task 变量有效：`retry` 开始新一轮时把它置回声明的初始值（见下文 `retry`）。stage 变量每次进入都会重新初始化，声明它是校验错误 |

| 类型 | 未声明 `initial` 时的值 |
|---|---|
| `bool` | `false` |
| `string` | `""` |
| `int` | `0` |
| `actor_set` | 空集合 |

- 任意 stage 的 action 都可以读写 task 变量；stage 变量只属于当前 stage。
- stage 变量不能与 task 变量同名（`variable_shadows_task_variable`）。
- task 变量和 stage 变量都只能由 action（operation、event、transition）修改；进入效果不能改变量。
- `result` 是内置的 task 级 `string` 变量，无需也不能声明。任务完成时，它为非空则写入 `task.result`。
- 变量持久化在 `tasks.task_variables` 和 `tasks.stage_variables`，不进入公开的 Task 视图。
- 变量名遵守标识符规则；保留字不能作为变量名。

### Operation

```json
{
  "name": "review_approved",
  "display_name": "批准",
  "description": "确认当前实现可以进入验收。所有 reviewer 都批准后，任务进入验收。",
  "roles": ["reviewer"],
  "action": "add event.actor to approved"
}
```

| 字段 | 说明 |
|---|---|
| `name` | operation 标识；同一 stage 内唯一 |
| `display_name` | 展示给人类或智能体的名称 |
| `description` | 展示给发送者，帮助判断是否执行 |
| `roles` | 允许发送该 operation 的 role；必填且非空，必须是本 stage `active_roles` 的子集 |
| `action` | 脚本；operation 被发送时执行 |

发送者必须是当前 stage 的 active actor，且其 active role 在 `roles` 中。operation 的 action 可以读取 `event.actor`（发送者）。

### Event

```json
{
  "event": "child.state_changed",
  "action": "if event.child.result == 'approved' { outcome = 'approved' }"
}
```

事件是系统内发生的事情。event 没有 role，也没有过滤条件；action 自己判断是否处理。

| `event` | 可读取的字段 |
|---|---|
| `task.created` | 无 |
| `task.state_changed` | `event.state` |
| `child.created` | `event.child.id`、`event.child.workflow`、`event.child.title` |
| `child.state_changed` | `event.child.id`、`event.child.workflow`、`event.child.state`、`event.child.result` |

- 同一 stage 内每个事件最多声明一次。
- 只监听直接子任务。
- 事件按 task 的事件流顺序逐个处理；处理时使用当时的 current stage。
- `task.state_changed` 的新 state 为 `completed` 时不投递。
- `task.created` 在初始 stage 进入并执行完 `created` 效果之后处理。

### 进入效果

```json
"created": [
  { "set_state": "in_progress" },
  {
    "create_child": {
      "workflow": "goal_clarification",
      "title": "项目文档撰写"
    }
  }
]
```

| 效果 | 说明 |
|---|---|
| `{ "set_state": "pending" \| "in_progress" \| "failed" }` | 修改 Task state；不能设为 `completed`（`set_state_completed`）。`failed` 让这次进入成为失败（可重试，`retry` 或 `abandon` 离开） |
| `{ "create_child": { "workflow": "...", "title": "..." } }` | 创建子 Task；workflow 必须能在定义所有者作用域内解析 |

- 每次进入 stage 都执行，包括初始进入、`to` 进入和自转移。
- 按声明顺序执行。
- 不能修改变量，不能直接完成任务。
- `create_child` 的 title 模板只能使用 `task.title` 和 `count_children`。

### 转移

```json
"transitions": [
  { "on": "changes_requested", "to": "implementation" },
  {
    "on": "approved ⊇ active_actors('reviewer')",
    "action": "result = 'approved'",
    "to": "ended"
  }
]
```

| 字段 | 说明 |
|---|---|
| `on` | 必填的非空文本 boolean 表达式；触发器的 action 执行完后按声明顺序求值 |
| `action` | 可选的语句脚本；`on` 匹配后、进入 `to` 前执行 |
| `to` | 目标 stage name、`ended` 或当前 stage 自己 |

- 第一条 `on` 为 true 的 transition 执行，后面的不再求值。
- transition 的 action 读不到 `event.*`；读写的变量与触发器 action 使用同一个合并作用域。
- 一次触发器至多执行一条 transition；进入新 stage 后不会再次求值。
- `retry` 重入失败阶段的 `retry_to` 指向的 stage，并立刻对新 stage 求值一次 transition：重入按一次新的进入处理
  （stage 变量重置、`created` 重新执行），失败那一次的痕迹也不带进新一轮——内置 `result` 被清空（失败那一次的
  答案不再是本轮的答案，否则读 `result` 的出口会立刻再触发一次），声明了 `reset_on_retry` 的 task 变量置回
  声明的初始值（失败出口读的正是这些进度计数，例如 `blocked_rounds`、`resubmit_rounds`；它们只在成功路径上
  归零，不重置就会让重试的一轮在第一次失败时回到同一个失败出口），然后按当前状态求值一次 transition。只在
  重入后等事件是不够的：停在失败阶段期间的 `child.state_changed` 已经被丢弃，而既没有 operation 也没有 role
  的 stage（如 `design_consistency_maintenance.waiting`）没有别的事件能唤醒它，任务会永远停在
  `in_progress`。没有 `retry_to` 的失败（平台 `failed` 操作保留 stage）走同一条路径，只是不重入
  stage：stage 变量照样按声明重新初始化，`created` 不重新执行，然后同样对留在的这个 stage 求值一次
  transition。
  重入目标决定状态：`retry_to` 指向「进入即失败」的 stage（`retry_to_failure_stage` 是后来才加的校验，旧版本仍可
  被任务 pin 住）时，进入的那一次已经判定失败，`retry` 保留 `Failed` 而不改回 `in_progress`——否则任务会
  停在「既不能推进、也不能再重试」的 stage 里。
- 自转移按一次新的进入处理：stage 变量重置为初始值、task 变量保留、`active_roles` 重新激活、`created` 重新执行。
- `to` 为 `ended` 时任务完成：若内置 `result` 非空则写入 `task.result`，写入 `completed_at`，清空 active actors；`task.stage` 保持为转移前的 stage。
- 完成要求依赖与直接子任务都已就位，但两处闸门都带同一组例外：`result` 为 `failed` / `infeasible` /
  `obsolete` / `abandoned` 时，停在这一刻的「失败」依赖或子任务不再阻挡——这些出口正是因为依赖或子任务
  没送达才发生，而 `failed` 不是终态，要求它先终态会让出口永远不可达。仍在 `pending` / `in_progress`
  的依赖和子任务照样拒绝（工作还在进行，不能在它下面收尾）。所以内置流程可以在子任务 `failed` 时进入
  `ended` 并设置 `result = 'failed'`，也可以在放弃时关掉一个还有失败子任务/失败依赖的任务。规则细节见
  `crates/domain/src/task/workflow.rs` 的 `complete`，状态口径见
  [state-machines](state-machines.md#task)。
- transition 不能创建子任务或设置 `task.state`。
- 没有任何 `on` 为 true 时，stage 不变，变量保留。

`ended` 是虚拟的完成目标，不是 stage：它不能出现在 `stages` 中，也不能作为 `initial_stage`。

## 脚本

operation、event 和 transition 的 action，以及 transition 的 `on`，使用同一套语言：action 是语句脚本，`on` 是必须返回 boolean 的表达式。完整语法见 [RFC 0007](../rfcs/0007-workflow-script-syntax.md)。

脚本看到的是合并作用域：task 变量、当前 stage 变量和内置 `result`。stage 变量不能与 task 变量同名，因此变量名没有歧义。

```text
approved = active_actors('reviewer')
add event.actor to approved
attempt = attempt + 1
completed = true
create_issue(
    kind = 'question',
    title = 'Project clarification: {task.title}',
    description = 'Discuss the project.',
    relation = 'clarifies'
)
if event.child.result == 'approved' {
    outcome = 'approved'
} else {
    next = true
}
```

```text
approved ⊇ active_actors('reviewer')
done and not rejected
count_children('iteration') >= 2
```

- 语句：赋值 `x = expr`、`add expr to x`、`create_issue(...)`、`if`/`else`、块；空 action 合法。
- 表达式：字面量、变量、`task.state`、`task.title`、`active_actors('role')`、`count_children('workflow')`、`count_active_children('workflow')`、`count_failed_children('workflow')`、`count_abandoned_children('workflow')`、布尔/比较/整数运算、括号。
- 类型只有 `bool`、`string`、`int`、`actor_set`，以及只在 event 上下文出现的 `actor` 和 `string?`。
- action 可以执行受控副作用（目前是 `create_issue`），但不能改变 task state/stage、不能完成任务；这些仍由 transition 和进入效果负责。
- `on` 必须是纯 boolean 表达式，没有副作用。
- 没有隐式转换、循环、函数定义、任意 I/O 或时钟。`count_children`、`count_active_children`、`count_failed_children` 和 `count_abandoned_children` 是唯一的受控读取，口径一致（`crates/domain/src/task/script.rs` 的 `child_count`）：带数据库连接时先查调用方事务里的 `tasks` 表，再并入本次 mutation 已 `create_child` 出来、还没落库的子任务，按 id 去重后计数；没有数据库的适配器（内存适配器、单元测试）数聚合快照里的已落库子任务（`WorkflowContext::stored_children`），而适配器把每个事件新建的子任务追加进它持有的聚合（`TaskMutation::children` 只是本次新建的那一半），所以同一批事件里前面事件落库的子任务在下一次 `WorkflowContext::new` 读快照时已经在里面。也就是说两条路径都把「同一次 action 里刚建出来的子任务」算进去（`create_issue(task_workflow = ...)` 的子 Task 在语句执行处就计入，见下文），结果相同；而**已落库子任务的状态只以数据库为准**：快照是在本轮事件之前读的，同一事务里 `tasks` 表的行可能已经被这些事件更新过，所以并集只并入本次 `create_child` 出来的那一半（`created_children`），绝不把快照里的已落库子任务按旧状态再加一遍。标题模板中的 `count_children` 在运行期同样优先按数据库计数，并集同样只并入这一半。
- `count_children` 统计所有 state 的直接子 Task；`count_active_children` 只统计 `pending` 和 `in_progress`，用于判断“还有没有未结束的子任务”；`count_failed_children` 只统计 `failed`，用于判断“有没有子任务停在平台失败态、还等着 retry 或 abandon”；`count_abandoned_children` 只统计“被人放弃的子任务”（`completed` 且 `result = 'abandoned'`），这类子任务既不是成功也不是失败，`count_children` 会把它们当成已完成，`count_failed_children` 又看不到它们。四者都按 `parent_id` 和 workflow 精确匹配，不递归。`failed` 不是终态：只要它还在，成功出口（`result` 不是 `failed` / `infeasible` / `obsolete` / `abandoned`）就无法 `complete_task`，所以“本轮成功结束”的判据要用 `count_active_children(...) == 0 and count_failed_children(...) == 0`，而不是只看活跃子任务；失败和放弃出口按上面的完成闸门只豁免“已经失败”的子任务，`pending` / `in_progress` 的子任务照样拒绝，所以这类出口不需要先等 `count_failed_children(...) == 0`（有失败子任务时它永不为真），但也不能拿来收掉还有活子任务的一轮。需要区分“放弃”时要额外读 `count_abandoned_children(...)`。
- 子任务状态的事件只在当前 stage 声明了对应 `event` 处理器时才会触发转移求值。用事件里的累加变量判断“还有多少子任务没结束”会在事件被别的 stage 丢弃时失准，所以判据优先读上面的 `count_*`：它们每次都从子任务当前状态重新计数。
- 发布时完成语法、类型、变量、role、workflow 引用和事件字段检查；运行期只可能发生整数溢出或子任务查询失败。
- 源文本上限 16 KiB，嵌套深度 32，语句数 1024。嵌套深度由解析器在递归时计数（`()` / `{}` 嵌套，`not` / `-` 这类前缀运算符链，以及 `else if` 链——它是 `if_statement` 自己的递归，不经过 `statement`，所以也单独计数），算子链（`+` 等迭代建树的部分）在解析后按 AST 深度检查，两边用同一个上限：能解析出来的脚本，遍历它的递归也是有界的。

### 创建 Issue

`create_issue` 只能出现在 action 中，参数全部使用命名参数和字符串字面量：

| 参数 | 必填 | 说明 |
|---|---|---|
| `kind` | 是 | `feedback` / `bug` / `question` / `idea` / `task_request` / `incident` |
| `title` | 是 | Title 模板，语法与 `create_child.title` 相同 |
| `description` | 否 | Issue 描述，默认空 |
| `relation` | 否 | 到当前 Task 的链接关系，默认 `clarifies` |
| `task_workflow` | 否 | 提供时先创建一个该 workflow 的子 Task（标题取 `task_title`），Issue 的链接指向这个**子 Task** 而不是当前 Task；发布校验要求该 workflow id 可解析（`script_unknown_workflow`） |
| `task_title` | 否 | `task_workflow` 子 Task 的标题模板；语法与 `title` 相同，上限也相同 |

带 `task_workflow` 时，子 Task 在**该语句执行的位置**创建（不是等整个 action 跑完），它的 id 也在
那里定下来，落库时就按这个 id 写：因此同一 action 里后面的 `count_children(...)` 和标题模板都看得到它
（与进入效果的 `create_child` 一致），而 action 之后求值的 transition 条件看到的是同一个子 Task，不会
出现「同一个表达式在一次 trigger 里两个答案」。执行时由任务引擎创建 Issue 和 TaskLink，并在处理该
trigger 的同一个事务里落库，TaskLink 的 `task_id` 指向这个子 Task。每次执行都会创建一条新 Issue；
需要幂等时，由脚本只在只触发一次的事件或 operation 中调用。

例子（`software_development.json` 的 `task.created` action）：
`create_issue(kind = 'question', title = '...', task_workflow = 'goal_clarification', task_title = '项目文档撰写')`。

## Title 模板

`create_child.title` 和 `create_issue.title` 是模板字符串：

| 模板 | 含义 |
|---|---|
| 普通文本 | 原样输出 |
| `{task.title}` | 父 Task 的标题 |
| `{count_children('iteration')}` | 当前 Task 下 workflow 为 `iteration` 的直接子 Task 数 |
| `{count_children('iteration') + 1}` | 计数加偏移 |
| `{{` / `}}` | 输出字面量 `{` / `}` |

限制：模板源码最多 500 字符；生成后的标题最多 200 字符且不能为空；`count_children` 引用的 workflow id 必须是合法的 key（小写字母开头，只含小写字母、数字、下划线）。

两类模板的上限落在不同位置，不能互相套用：

- `create_child.title` 是 AST 字段（`TitleTemplate` 的自定义 `Deserialize` 直接调 `parse`），所以源码上限与计数偏移上限在**请求反序列化时**强制：超限或 id 非法的 body 直接 422，草稿根本存不下来，发布校验看不到这两种情况，只能由编辑器在写入前收口。
- `create_issue` 的 `title` / `task_title` 是脚本字符串里的字面量：body 反序列化只把它当普通 `String`，`TitleTemplate::parse` 要到发布校验（以及运行期每次编译）才被调用，所以**草稿可以保存**，超限或 id 形状非法由发布以 `script_invalid_title` 拒绝，报错位置是那条 `create_issue(...)` 所在的脚本字段（`action` / `on`），不是模板本身。
- 两类模板的 `count_children` id 都在发布时对 workflow 目录校验：`create_child.title` 报 `unknown_workflow`（`title.validate`），`create_issue` 的模板报 `script_unknown_workflow`（脚本 checker，与同一个 id 写成表达式同一条判据、同一行位置）。未知 id 在运行期不会失败，`render_async` 只按 id 统计 `tasks` 行数，查不到就是 0，所以这条只能在发布时拦。

生成标题的规则里，模板自己能决定的部分（没有任何 `{task.title}` / 计数且文本全空、固定文本本身已超过 200 字符）在发布校验时报错（`create_child.title` 报 `empty_title` / `title_too_long`，`create_issue` 的模板报 `script_invalid_title`），其余部分在运行期渲染时检查。

## 运行时管线

```text
trigger (operation | event)
  → 执行 action
  → 按声明顺序求值 transitions
       first `on` 为 true
         → 执行 transition 的可选 action
         → `to` 为 ended：任务完成，非空的 `result` 写入 task.result
         → 否则进入 `to` 指定的 stage
  → 至多执行一条 transition
  → 目标 stage：重置 stage 变量、保留 task 变量、激活 role、执行 created effects
```

各类触发器：

| 触发器 | 行为 |
|---|---|
| operation | 校验 operation 已声明且发送者有权限；`pending` → `in_progress`；执行 action；求值 transitions |
| `task.created` | 初始 stage 的 `created` 效果执行完后处理 event action；然后求值一次 transitions |
| `task.state_changed` | 当前 stage 声明的 handler 执行 action；然后求值 transitions |
| `child.created` / `child.state_changed` | 当前 stage 声明的 handler 执行 action；然后求值 transitions |
| `ActorBound` | 只刷新 active actors |
| `DispatchRequested` | 无操作 |

Task 创建时初始化 task 变量（含 `result = ""`）、进入初始 stage（初始化 stage 变量、激活 role、执行进入效果），然后处理 `task.created` 并求值一次 transitions。

## 作用域与版本

- workflow id 全局唯一、不可变；定义不删除，已发布版本不可变。
- 平台定义只能引用平台定义；账户定义可以引用平台定义和同一账户的定义。跨账户引用在发布时拒绝。
- Task 固定 `(workflow, workflow_version)`。Root Task 固定项目创建时的版本；子 Task 固定创建时按定义所有者作用域解析到的最新版本。
- 运行时按固定版本执行，后来的发布不会改变已有 Task 的行为。

## 发布校验

校验入口是 `POST /api/v1/workflows/{id}/validate`；发布前执行同一套规则。

Error（阻止发布）包括：

- 未知 `schema_version`；没有 stage；超过 200 个 stage、50 个角色、500 条 transition 或 1 MiB 序列化大小。
- 非法或重复的 stage/role name；stage 名为保留的 `ended`；`initial_stage` 缺失或未知。
- `active_roles` 引用未声明角色或重复；`assignment` 缺失或非法。
- 变量名非法或为保留字；`display_name` 缺失或超长；stage 变量与 task 变量同名；`initial` 与声明类型不匹配；stage 变量声明 `reset_on_retry`（`reset_on_retry_on_stage_variable`，stage 变量每次进入都会重新初始化）。
- operation 名称非法、重复；`display_name` / `description` 超长；`roles` 为空或不是 `active_roles` 的子集。
- 同一 stage 重复声明同一 event。
- `set_state` 设为 `completed`；`create_child` 的 workflow 无法解析；title 模板非法。
- `reject_to` / `retry_to` 不是已声明的 stage（`unknown_reject_stage` / `unknown_retry_stage`）；`retry_to` 指向进入即失败的 stage（`retry_to_failure_stage`，含自指：失败 stage 和 `created` 里 `set_state: failed` 的 stage 都算）。
- transition 的 `on` 为空或脚本非法；`to` 不是已声明的 stage，也不是 `ended`。
- operation/event/transition 的 action 和 `on` 的语法、类型、变量、role、workflow 和事件字段错误（`script_*` 错误码）。

Warning（允许发布）包括：

- 不是 `initial_stage`、也没有任何 transition、`reject_to` 或 `retry_to` 指向的 stage（`unreachable_stage`）。
- 没有声明任何 transition 的 dead-end stage（自转移也算 transition）；既没有 role、operation、event、
  transition 也没有 `retry_to` 的 stage 也只在这里警告，任务进入后会停在 `in_progress`（见「失败 stage」）。
- 声明了 operation 但没有 `active_roles` 的 stage。
- 声明但从未激活的角色；声明但从未被读取的变量。
- `on` 读取的变量都没有被任何 action 写入，可能永远不会触发（task 变量按整个 workflow 统计）。

错误和警告都带 AST 路径（如 `stages[2].transitions[0].on`），编辑器用它定位到具体行。
