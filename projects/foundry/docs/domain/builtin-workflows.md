# 内置流程

当前实现 50 个平台流程，随二进制发布，启动时播种为平台定义的 v1。它们是系统目录的一部分，不是业务数据：没有项目、账户或 Task 会被自动创建。

RFC 0008 的完整生命周期还包括需求基线、变更请求、事故响应和项目退役；下表后半部分是尚未实现的计划项，落地时必须按“新增流程”更新 `definitions/`、`builtin.rs` 的 `SOURCES` 和本文档。

内置流程由平台随应用发布，但**已发布的版本不可变**：启动时 `seed_builtin_workflows`
（`crates/adapters/postgres/src/workflow.rs`）只在 v1 不存在时插入它；如果代码中的内置定义
与已发布的 v1 不同，就把改动后的定义发布成 `max(version)+1` 的新版本（打一条
`builtin workflow changed; publishing it as a new version`），v1 保持原样。pin 到 v1 的
存量任务继续按旧 AST 运行，新任务使用最新可见版本；内置定义与数据库不一致不会拒绝启动。

`DISABLED_WORKFLOWS`（`builtin.rs`）中的流程仍保留在目录里，以便已存在的任务能解析自己 pin 的版本，但
它们不出现在流程列表里、也不接受**从外部**新建任务（`TaskService::create_task`/`spawn_children`、
`TriggerService::create`）；阶段里的 `create_child` 属于工作流内部创建，不受这份清单限制——
`project` 就是这样创建同样已停用的 `test_planning`/`iteration` 子任务的。下表中标为「已停用」。

状态列只有三种取值：已实现（可用）、已停用（`DISABLED_WORKFLOWS`）、计划（尚未实现）。

| id | 标题 | 用途 | 状态 |
|---|---|---|---|
| `empty` | Empty (no-op) | 不声明阶段和角色；用于测试和空 Task | 已实现 |
| `project` | Project lifecycle | 旧项目生命周期模板：不是根流程（`ENABLED_ROOT_WORKFLOWS` 只有 `software_development`），也没有任何生产者会创建它；它的阶段还会用 `create_child` 创建同样已停用的 `test_planning`/`iteration` 子任务 | 已停用（与它创建的子流程 `test_planning`/`iteration` 一起停用） |
| `software_development` | Software development | 迭代式根流程：创建项目澄清、需求设计/交互设计/视觉设计/架构设计/详细设计/开发/测试七个长期迭代和分诊；阶段验收通过时自动创建下一阶段池内 Issue，测试通过后创建 release 子任务 | 已实现 |
| `feedback_cycle` | Continuous feedback cycle | 并行审计需求、技术设计、代码、测试和产品试用，去重后转成后续 Issue | 已实现 |
| `requirements_iteration` | Requirements design iteration | 从需求池选批，创建 `requirement_design` 任务；任务 finalizer 向下游交互池交 Issue | 已实现 |
| `requirement_design` | Requirement design | Design → L2/L3/L4/L5 reviewers → merge request → human review → finalize；每个 reviewer 只守自己的等级 | 已实现 |
| `interaction_design_iteration` | Interaction design iteration | 从交互池选批，创建 `interaction_design` 任务；任务 finalizer 向下游视觉设计池交 Issue | 已实现 |
| `visual_design_iteration` | Visual design iteration | 从视觉设计池选批，创建 `visual_design` 任务；任务 finalizer 向下游架构设计池交 Issue | 已实现 |
| `architecture_design_iteration` | Architecture design iteration | 从架构设计池选批，创建 `architecture_design` 任务；任务 finalizer 向下游详细设计池交 Issue | 已实现 |
| `detailed_design_iteration` | Detailed design iteration | 从详细设计池选批，创建 `detailed_design` 任务；任务 finalizer 向下游开发池交 Issue | 已实现 |
| `test_iteration` | Test iteration | 从测试池选批，创建 `integration_test` 任务，验收后关闭 Issue | 已实现 |
| `requirements_audit` | Requirements audit | 需求反馈审计叶子流程 | 已实现 |
| `design_audit` | Design audit | 技术设计反馈审计叶子流程 | 已实现 |
| `code_audit` | Code audit | 代码反馈审计叶子流程 | 已实现 |
| `test_audit` | Test audit | 测试反馈审计叶子流程 | 已实现 |
| `product_audit` | Product audit | 产品试用反馈审计叶子流程 | 已实现 |
| `maintenance_development` | Maintenance development | 长期运行的维护根流程；创建分诊子任务，适合已经完成生命周期、只需要持续维护的项目 | 已实现 |
| `autonomous_software_development` | Autonomous software development | 早期完整生命周期根流程：目标澄清 → 需求 → 交互设计 → 架构 → 详细设计 → 测试计划 → 迭代开发 → 测试执行 → 设计基线 → 发布 → 长期运行 | 已停用（与它创建的子流程 `test_planning`/`iteration` 一起停用） |
| `daily_check` | Daily check | 并行创建需求设计检查、技术设计检查、代码检查、日常测试，汇总后分流到七个 Issue 池（requirements / interaction / visual / architecture_design / detailed_design / development / tests） | 已实现 |
| `goal_clarification` | 项目文档撰写 | 澄清并撰写项目文档；Clarifier → Writer → 文风 Reviewer → 内容 Reviewer → 人类合并请求审批 | 已实现 |
| `requirements_discovery` | Requirements discovery | 发现初始需求池（独立流程；项目主流程已跳过） | 已停用 |
| `requirements_analysis` | Requirements analysis | 在设计空间 requirement 空间中工作；Analyst → Definition/Content/Style Reviewer → 合并请求审批 | 已实现 |
| `interaction_design` | Interaction design | Design → L2/L3/L4/L5 reviewers → merge request → human review → finalize；交互空间质量分级 | 已实现 |
| `visual_design` | Visual design | Design → L2/L3/L4/L5 reviewers → merge request → human review → finalize；每个交互元素的效果图质量分级 | 已实现 |
| `architecture_design` | Architecture design | Design → L2/L3/L4/L5 reviewers → merge request → human review → finalize；技术设计空间架构质量分级 | 已实现 |
| `detailed_design` | Detailed design | Design → L2/L3/L4/L5 reviewers → merge request → human review → finalize；技术设计空间详细设计质量分级 | 已实现 |
| `test_planning` | Test planning | 旧锚点文档流程 | 已停用 |
| `test_execution` | Test execution | 测试证据写入任务评论；Executor → Reviewer → 人类评审 | 已实现 |
| `integration_test` | Integration test | L2 → L3 → L4 → L5 顺序测试真实产物，finalizer 评价产品等级；产品等级允许下降 | 已实现 |
| `roadmap` | Roadmap | 制定路线图 | 已停用 |
| `iteration` | Iteration | 规划、实现、评审和验收一个迭代；开发证据写入任务评论 | 已停用 |
| `release` | Release | 候选、验证、批准、部署和观察；由测试验收通过时的 `handoff_release` 用 `task_spawn_children` 创建 | 已实现 |
| `project_review` | Project review | 项目复盘 | 已停用 |
| `arche_merge` | Arche merge | 设计空间合并请求的人类审核与快进合并 | 已实现 |
| `code_summary_group` | Code summary group | 按文件组总结设计，经过文风和内容审查后自动合入集成分支 | 已停用 |
| `design_consistency_maintenance` | Technical design consistency | 扫描代码变化、结构盘点与设计更新、集成审查、人类审批和最终合入；分组与 `code_summary_group` 组任务只出现在 pin 到旧版本的历史任务里 | 已停用 |
| `issue_triage` | Issue triage | 分诊 Issue、判断根因、创建设计/开发任务 | 已停用 |
| `design_change` | Design change | 分析设计影响、修改设计空间、设计审查 | 已停用 |
| `code_develop` | Code development | Develop → test → Git MR → L2/L3/L4/L5 reviewers → human review → merge → finalize → cleanup | 已实现 |
| `style_inspection` | Code style inspection | 检查现有代码风格并上报 Issue | 已实现 |
| `logic_inspection` | Code logic inspection | 检查现有代码逻辑并上报 Issue | 已实现 |
| `cohesion_inspection` | Code cohesion inspection | 检查内聚/耦合并上报 Issue | 已实现 |
| `consistency_inspection` | Code-design consistency inspection | 检查代码与设计空间一致性并上报 Issue | 已实现 |
| `design_inspection` | Design inspection | 检查设计文档、边界和接口并上报 Issue | 已实现 |
| `design` | Design | 旧设计流程：Design → Design review → 人类接受 | 已实现 |
| `design_baseline` | Design baseline | 从源码逐文件建立设计基线；architect → 文风/内容审查 → 集成 → 人类接受 | 已实现 |
| `design_correction` | Design correction | 按问题修正既有设计：分析 → 设计 → 审查 → 人类接受 | 已实现 |
| `design_iteration` | Design iteration | 从设计池选批，创建 `design` 任务；verifier 判定本轮是否完成 | 已实现 |
| `development_iteration` | Development iteration | 从开发池选批，创建 `code_develop` 任务；verifier 判定本轮是否完成 | 已实现 |
| `triage` | Issue triage | 常驻分诊流程：领取池内 Issue、分诊、创建后续任务 | 已实现 |
| `requirements_baseline` | Requirements baseline | 固定一批已批准需求并生成基线 | 计划 |
| `change_request` | Change request | 影响分析、验证计划、批准、关闭 | 计划 |
| `incident_response` | Incident response | 分级、止损、修复、复盘 | 计划 |
| `project_retirement` | Project retirement | 依赖、数据、迁移、归档 | 计划 |


## 自主生产线与人工角色

- 项目只能由人类账户创建；智能体不能创建项目。
- `software_development` 是推荐根流程：项目创建后直接创建项目澄清、需求设计/交互设计/视觉设计/架构设计/详细设计/开发/测试七个长期迭代和分诊。澄清、需求设计、交互设计、视觉设计、架构设计、详细设计、开发、测试智能体通过 Arche 读取项目说明书和源码；阶段验收通过时用池内 Issue 交接，测试通过后创建 `release` 子任务。
- `autonomous_software_development` 已停用（与 `project` 一样是早期生命周期的第二份定义），只为历史任务保留在
  目录里以便解析 pinned 版本；`maintenance_development` 用于只需长期维护的项目。
- 人类只承担三类工作：创建项目、回答澄清、审批。其他撰写、实现、评审、测试、合入、发布均由平台 Agent 执行。
- 项目设置中的“跳过所有人工审批”开启后，所有人类审批阶段自动通过，包括设计空间合并请求：
  - 设计空间合并请求由平台自动审批并执行快进合入；缺少 MR 时先自动创建；
  - 任何 `merge` 审批都只在合并请求服务完成审批并按 source commit 快进目标分支后发出；任务引擎不会把 `merge` 直接送给工作流；
  - 目标澄清、项目文档、需求分析、设计、代码变更、路线图、需求发现、项目复盘等人工审批都由平台自动完成。
  - 执行这一项的是 Postgres 后端的 `TaskDispatcher`（`try_auto_approve_human_review`：读项目设置、按阶段选
    操作、绑定审批角色后发 `SendOperation`）。memory 后端（本地开发、测试、demo）只在任务进入
    `human_review` 后停下，不会自动审批；需要覆盖这个设置的用例必须跑在 Postgres 上。
- 发布约定：Agent 在项目工作区执行 `scripts/release.sh`、`scripts/verify.sh`、`scripts/deploy.sh`、`scripts/observe.sh`（存在时）；缺失时使用项目构建/测试，部署和观察必须由项目提供脚本，避免伪造成功。

## 技术设计一致性维护

`software_development` 是推荐的项目根流程；`design_consistency_maintenance` 已停用（`DISABLED_WORKFLOWS`），
外部入口全部拒绝：`TriggerService::create` 对停用流程返回 422，控制台的触发器表单
（`trigger_workflow_options`）与流程列表也不再列出它，`TaskService::create_task`/`spawn_children` 同样拒绝。
唯一还能出现新实例的入口是把项目的根流程显式指向它：`ProjectService::create` 解析已发布的平台流程时不检查
这份清单。已有的历史任务继续按自己 pin 的版本解析运行。

`dispatch` 阶段由 Scanner 智能体完成基础同步和变化扫描，完成后直接发送 `dispatch:groups_created` 进入结构
盘点，新建任务不创建 `code_summary_group` 子任务。operation 的机器名 `name` 沿用 `groups_created`
（`display_name` 已改为「扫描完成」）：技能文本随二进制提供、不随工作流版本化
（`crates/agent-runtime/src/skills.rs`），发送方按 `name` 发送，pin 到旧版本的任务和当前的发送方发的都是
`groups_created`，改名会让技能里的发送名和新定义对不上；本版本里 `groups_created` 只表示「扫描完成」，
不再创建组。本流程不在 `dispatch` 里声明 `create_child`：分组是按扫描结果动态切分的，
定义期无法枚举，而 `code_summary_group` 已停用、外部 `spawn_children` 会拒绝，所以新建
任务走不到组分支。新建任务的实际路径因此是 `groups_created` →（`scanned` 为真、没有组子任务）`structure_survey`
→ `structure_synthesis` → … → `merge` → `cleanup`。`waiting` 只服务于还有在飞（`pending`/`in_progress`）
组子任务的轮次：`dispatch` 的出口按 `count_active_children('code_summary_group') > 0 → waiting` 把在飞组交给
`waiting` 之后才判扫描报告，重试重新进入 `dispatch` 时仍有在飞组任务也走它，此时不重扫一遍。`failed`
（基础同步或扫描失败，action 写 `result = 'failed'`）是唯一排在它前面的出口：`waiting` 只在
`child.state_changed` 上重新求值、本身不读 `result`，组正常合入后轮次会一路走到 `cleanup` 用
`result = 'completed'` 覆盖掉失败结论，所以带在飞组的轮次也必须先按 `result == 'failed' → dispatch_failed`
收尾。扫描完成（`scanned`）或报「没有变化」
（`no_changes`）、且已经没有活跃组时不再经过 `waiting`，`dispatch` 在 `scanned` / `no_changes` 这两条「本轮
结束」的出口之前先判组是否正常收尾：有 `failed` 或 `abandoned` 的组 → `waiting_failed`（action 写
`result = 'failed'`，`retry_to: waiting`）。组都正常合入时两种报告都进 `structure_survey`：`scanned` 直接
走它，`no_changes` 只在本轮没有组子任务时才结束为 `ended` + `result = 'no_changes'`，有组子任务时同样走
`structure_survey`——组合入的是集成分支，集成分支还要经 `structure_survey` … `integration_review` →
`human_review` → `merge` 才能落到设计空间主分支，用 `no_changes` 结束这一轮会把整条集成分支丢掉。所以
`no_changes` 只结束「没有组」的轮次（本版本新建的每个任务都是这一类），既不会把一个被放弃/失败的组报成
「设计空间已经和代码一致」，也不会丢掉已经合入集成分支的设计；这条判据只覆盖这两个出口，扫描还没完成时
`dispatch` 仍然等 Scanner 的报告。这样组已经全部结束的轮次不会停在 `waiting`——它只等
`child.state_changed`，而已结束的组再也不会发这个事件，轮次会卡在一个既无角色也无操作的阶段。历史任务的
组子任务串行执行，依次经过 summary、文风审查、内容审查、合入集成分支和删除组分支。

`scanned` 变量和上面这条不依赖子任务的出口是本版本新发布的语义，只对拿到本版本的任务生效：pin 到更早版本
的任务继续跑旧 AST，旧版 `groups_created` 的 action 为空、出口只有 `count_children('code_summary_group') > 0`，
所以没有组子任务时发送它不产生任何转移——任务停在 `dispatch`，既不会进 `dispatch_failed`，也没有事件再唤醒
Scanner。pin 的版本号由 `task_get` 的 `workflow_version` 直接给出；但技能文本随二进制提供、不随工作流版本化
（`crates/agent-runtime/src/skills.rs`），里面没有「哪个版本号开始声明 `scanned`」的映射，所以 Scanner 无法只凭
版本号判断该走哪条路，`skills/design-consistency.md` 要求它在发送 `dispatch:groups_created` 之后用 `task_get`
确认 `stage` 已离开 `dispatch`：仍停在 `dispatch`、又没有 `code_summary_group` 子任务（`task_children`）时，它
pin 的是没有本出口的旧版本，此时不要重扫，也不要再发 `groups_created` 或 `no_changes`（旧版会把后者当成
“设计空间已经和代码一致”收尾），只在任务评论里写明 `workflow_version` 并结束本轮。这类在途任务必须显式
处理：把它们的 pin 迁移到本版本，或 abandon 之后按新版本重建（见本文件「修改内置流程」）；在迁移之前不要
按新步骤再跑一轮。

进入 `structure_survey` 后（历史任务是等所有组完成后），模块架构师先盘点系统和元素，再执行
`structure_synthesis`（逐系统划分模块、绑定唯一成员、写模块文档），然后由独立的结构审查和文风审查两个
阶段把关。通过后创建集成分支到 DS 主分支的最终 MR，进行集成内容审查和人类审批；合入前清理设计评论，
合入后删除集成分支。

以下组分支细节只适用于 pin 到旧版本、仍带 `code_summary_group` 子任务的历史任务。组任务失败进入 `failed`
阶段（重试回到 `summary`），组分支删除失败进入 `cleanup_failed`（重试只回到 `cleanup` 重删分支）；两者
都可由项目维护者重试或放弃，重试复用同一 Task 和同一 MR。

`waiting` 阶段的判据读组任务**当前状态**，不用事件累加：`count_failed_children('code_summary_group') > 0`
时本轮进入 `waiting_failed`（失败的组不是终态，串行排在它后面的组因为依赖未满足不会启动，所以没有可等
的东西；维护者重试失败组后它们才会继续），`count_abandoned_children('code_summary_group') > 0` 且没有
活跃组时同样进入 `waiting_failed`——被放弃的组是 `completed` + `result = 'abandoned'`，`count_children`
会把它当成功、`count_failed_children` 看不到它，只有这个判据能发现「这一组设计从未合入」。
`waiting_failed` 是带 `retry_to: waiting` 的失败阶段：本轮停在可重试的 `Failed`，重试失败的组（复用同一
Task 和同一 MR）之后重试本轮，`waiting` 重新判定，剩下的组继续执行、集成分支照常审查合入并清理。重试本轮
时 `waiting` 是按组任务**当前状态**立刻求值一次的，不等事件：`waiting_failed` 期间组报告的
`child.state_changed` 都被丢弃了，重入后如果还等事件，这一轮就再也不会被求值。所以顺序是「先重试失败的组、
再重试本轮」——组还是 `failed` 时重试本轮，会立刻又停在 `waiting_failed`，这时再重试组即可。只剩
`abandoned` 组时没有这条恢复路径：被放弃的组是 `completed`，不能再 retry，重试本轮只会重新进入 `waiting`
并再次判成 `waiting_failed`（原地弹回），这类轮次只能 `abandon` 整轮。它不用
`ended` + `result = 'failed'` 结束，因为那是终态：父任务 `Completed` 之后，仍然 `pending` 的组和已经建好
的集成分支都再没有阶段能收口（这些组也只能被人工逐个放弃）。`waiting` 的 `child.state_changed` 事件不写
任何变量，它只是让阶段在组报告状态时重新判定 transition。

## Code summary group

`code_summary_group` 处理一个约 50 个文件的组：

| Stage | 角色 | 说明 |
|---|---|---|
| `summary` | summarizer（agent） | 只处理任务 input 中的文件，创建或复用具 MR |
| `style_review` | style_reviewer（agent） | 只检查设计文字 |
| `content_review` | content_reviewer（agent） | 检查本组全部设计内容和对象关系 |
| `merge` | merger（agent） | 快进合入集成分支；冲突转冲突解决 |
| `cleanup` | merger（agent） | 删除组分支 |
| `conflict_resolution` | conflict_resolver（agent） | 重置组分支并重新生成，复用同一 MR |
| `cleanup_failed` | 无 | 组分支删除失败；人类重试回到 `cleanup`（只重删分支）或放弃 |
| `failed` | 无 | 人类重试回到 `summary`（重新总结整组）或放弃 |

组 MR 合入集成分支不需要人类审批。

`summary` 阶段是否「已经有东西在等审查/合入」由平台记录回答（`merge_request get_for_task`），
不看本地分支：本地有同名分支既不代表它推送成功（上一轮 `arche push` 失败时重试就停在这种形状），
也不代表这一轮有内容要评审（`prepare` 在没有改动时也会从目标分支建出这个分支）。因此：本轮暂存了改动
→ 提交、推送、提交 MR；没有暂存改动、平台还没有 MR、但分支相对 `group_target_branch` 有内容
（`arche diff --ref`）→ 重新 `arche push`（幂等）后再提交 MR，这样一次失败的推送能在重试中收敛；
没有内容可提交 → 走 `skipped`（`result = 'unchanged'`），不推送也不创建 MR——推送一个 head 等于目标
分支的分支只会换来平台的 `source branch has no new commit`，让本组每轮都 `failed`；`arche diff --ref`
本身失败（引用解析不到、shell 报错、超时）不算「没有内容」：这时分支里有没有东西是未知的，走
`skipped` 会把这组已经提交的设计当成「已经和代码一致」静默丢掉，所以它让本组 `failed`（可见、可重试）；
其余情况复用平台已记录的 MR。

`submitted` 与 `resubmitted` 分开表达「这一轮有没有新内容」：summary 节点把本轮是否产生改动写成
`changed` 交给 agentd，`submitted + changed` 发 `submitted`（新内容，`resubmit_rounds` 归零），
`submitted + !changed` 发 `resubmitted`（提交的仍是上一轮审查过的那份内容）。`resubmit_rounds >= 2`
时直接进入可重试的 `failed` 阶段，不再把同一份内容送进审查——否则「打回 + 模型认为无需改动」会形成
`summary → review → summary` 的无界回路（每轮一次完整 LLM 运行，父任务永远等不到这一组结束）。

## Arche merge

`arche_merge` 是合并请求专用的审核流程。合并请求本身只保存源/目标分支、创建时的两个 commit 和合并结果；审核人、审批、评论和操作历史全部来自该 Task。

| Stage | active roles | operation |
|---|---|---|
| `review` | `reviewer`（human） | `review_approved` 写 `decision = 'approved'` → `merge`；`review_rejected` 写 `decision = 'rejected'`，完成并设置 `result = 'rejected'` |
| `merge` | `reviewer`（human） | `merge` 写 `merged = true`，完成并设置 `result = 'merged'`；`close` 写 `result = 'closed'`，完成 |

创建合并请求时，Foundry 同时创建这个 Task，并把项目里的一位真人成员绑定到 `reviewer` 角色；通常优先选择不是创建者的成员。合并请求没有独立的审批状态或审批人表，页面和 API 都从 Task 读取 `allowed_operations`。快进合并由 Foundry 执行，成功后自动删除源分支（受保护分支除外），再发送 `merge` operation 完成任务。清理阶段再次删除同一分支是幂等操作。

## Project lifecycle

根 Task 没有角色，也不接收 operation；它只通过 `child.state_changed` 事件推进。创建时：

1. 进入 `goal`；
2. `set_state in_progress`；
3. 创建 `goal_clarification` 子 Task。

每个 stage 声明 `outcome` 变量。子 Task 完成时，event action 根据其 `result` 写入 `outcome`；对应的 transition 再推进 stage 或完成任务：

| Stage | 创建的子流程 | 子 Task 完成后的转移 |
|---|---|---|
| `goal` | `goal_clarification` | `approved` → `requirements_analysis`；失败结果 → 完成任务，`result = 'failed'` |
| `requirements_analysis` | `requirements_analysis` | `approved` → `interaction_design`；失败结果 → 完成任务，`result = 'failed'` |
| `interaction_design` | `interaction_design` | `approved` → `architecture`；失败结果 → 完成任务，`result = 'failed'` |
| `architecture` | `architecture_design` | `approved` → `detailed_design`；失败结果 → 完成任务，`result = 'failed'` |
| `detailed_design` | `detailed_design` | `approved` → `test_planning`；失败结果 → 完成任务，`result = 'failed'` |
| `test_planning` | `test_planning` | `approved` → `iteration`；失败结果 → 完成任务，`result = 'failed'` |
| `iteration` | `iteration` | `approved` → `test_execution`；其他完成结果（含 `abandoned`）→ 完成任务，`result = 'failed'` |
| `test_execution` | `test_execution` | `approved` → 完成任务，`result = 'approved'`；失败结果 → 完成任务，`result = 'failed'` |

失败结果指 `failed`、`infeasible` 或 `obsolete`；`iteration` 只把 `completed`/`approved` 当成功，其余完成结果（`abandoned` 等）一律按失败收尾，所以放弃一轮迭代不会重开下一轮，根 Task 直接以 `result = 'failed'` 结束——与 `autonomous_software_development` 的 `development` 一致。该阶段只创建一个子 Task，标题仍按 `Iteration {count_children('iteration') + 1}` 生成（即为 `Iteration 1`）。

根 Task 不会自动重试失败；它以 `failed` 完成后停在固定版本，等待人工处理。

## 项目文档撰写

| Stage | active roles | operation |
|---|---|---|
| `clarification` | `clarifier` | `started`；`completed` 写 `completed = true` → `writing` |
| `writing` | `writer` | `started`；`completed` 写 `completed = true` → `style_review` |
| `style_review` | `style_reviewer` | `approved` 写 `decision = 'approved'` → `content_review`；`rejected` 写 `decision = 'rejected'` → `writing` |
| `content_review` | `content_reviewer` | `approved` 写 `decision = 'approved'` → `human_review`；`rejected` 写 `decision = 'rejected'` → `writing` |
| `human_review` | `acceptor` | `merge` 写 `decision = 'approved'`，合并 MR 后完成并设置 `result = 'approved'`，同时创建需求池 Issue `需求设计`；`rejected` 写 `decision = 'rejected'` → `writing` |

`clarifier`、`writer`、`style_reviewer` 和 `content_reviewer` 都是 agent 角色。Writer 在 `project-document-<task-id>` 分支撰写并推送 `project/document`，两个 Reviewer 检出同一分支审查；Reviewer 打回时任务回到 `writing`。内容审查通过后由内容审查智能体创建到 `main` 的合并请求；人类在 MR 页面审批，平台快进合并 `main` 后发送 `human_review:merge` 完成任务。任务完成时创建 `kind = task_request` 的 Issue 到需求池，描述要求按 `project/document` 进行需求分析；`requirements_iteration` 的 Dispatcher 会把它分派为 `requirement_design` 子任务。

## 阶段交接

每个阶段验收通过时创建下一阶段的池内 Issue，保证主链不会停在空池上：

| 当前阶段完成 | 下一跳 |
|---|---|
| 项目说明书 MR 合入 | `pool = requirements` 的 `需求设计` Issue |
| `requirements_analysis` 完成 | 为每个需求 Issue 创建 `pool = design` 的 `Design: <需求标题>` Issue |
| `design` / `design_baseline` 完成 | 为每个设计 Issue 创建 `pool = development` 的 `Development: <设计标题>` Issue |
| `code_develop` 完成 | 为每个开发 Issue 创建 `pool = tests` 的 `Test: <开发标题>` Issue |
| `test_iteration` 的 verifier 判定本轮 `integration_test` 全部通过（`verify:ready`） | 在该测试迭代任务下创建 `release` 子任务 |

交接 Issue 使用 `handoff:<next_pool>:<source_issue_id>` 标签去重；同一来源 Issue 已有未关闭的交接时不会重复创建。`issue_create` 的 `pool` 参数让 Issue 直接以 `Pooled` 状态创建，不再经过分诊。

所有设计空间写入都必须有合并请求：`goal_clarification`、`design`、`design_change`、`design_correction`、`design_baseline` 进入 `human_review` 时，control-plane 会检查任务是否已有 MR，没有就按标准分支名补建；任务 API 和页面在没有 MR 时拒绝 `merge`/`approved`，只能从 MR 页面审批。标准分支为 `project-document-<task-id>`、`design/<task-id>`、`design-change/<task-id>`、`design-correction/<task-id>`、`design-baseline/<task-id>`。

## Iteration

| Stage | active roles | operation |
|---|---|---|
| `implementation` | `implementer` | `started`；`implementation_complete` 写 `completed = true` → `review` |
| `review` | `reviewer` | `review_approved` 写 `decision = 'approved'` → `acceptance`；`changes_requested` 写 `decision = 'changes_requested'` → `implementation` |
| `acceptance` | `acceptor` | `approved` 写 `decision = 'approved'`，完成并设置 `result = 'approved'`；`rejected` 写 `decision = 'rejected'` → `implementation` |

`acceptor` 是 `any`（人类可以承担），`implementer` 和 `reviewer` 是 `agent`。每个 stage 的 `started` 没有 action，也不触发 transition；它只用于把 `pending` 推进到 `in_progress`。`completed` 和 `decision` 是 stage 变量，进入 stage 时重置。

开发阶段的代码在项目工作区中由 Implementer 编写。Implementer 运行构建和测试，把变更集、代码引用、命令结果和证据写入任务评论；Development Reviewer 独立检查工作区 diff 并重跑构建/测试；人类在验收阶段审批。

## 测试执行

`test_execution` 使用 `work → review → human_review` 结构：`executor`（agent）启动真实产物、像用户一样操作、观察日志和截图，把证据写入任务评论；`reviewer`（agent）核对证据；人类在 `human_review` 审批。

## Release

| Stage | active roles | operation |
|---|---|---|
| `candidate` | `release_manager` | `started`；`completed` 写 `completed = true` → `verification` |
| `verification` | `verifier` | `verified` 写 `outcome = 'verified'` → `approval`；`verification_failed` 写 `outcome = 'failed'` → `candidate` |
| `approval` | `approver` | `approved` 写 `decision = 'approved'` → `deployment`；`rejected` 写 `decision = 'rejected'` → `candidate` |
| `deployment` | `deployer` | `deployed` 写 `outcome = 'deployed'` → `observation`；`deploy_failed` 写 `outcome = 'failed'` → `candidate` |
| `observation` | `observer` | `healthy` 写 `outcome = 'healthy'`，完成并设置 `result = 'released'`；`unhealthy` 写 `outcome = 'unhealthy'` → `candidate` |

失败分支都回到 `candidate`，由 release manager 重新准备候选。每个 stage 同样声明无 action 的 `started`。

## 单个评审流程

`requirements_discovery`、`roadmap`、`project_review` 结构相同：

| Stage | active roles | operation |
|---|---|---|
| `work` | 第一位角色（`discoverer` / `planner` / `reviewer`） | `started`；`completed` 写 `completed = true` → `human_review` |
| `human_review` | `acceptor` | `approved` 写 `decision = 'approved'`，完成并设置 `result = 'approved'`；`rejected` 写 `decision = 'rejected'` → `work` |

`requirements_analysis` 的 `analyst` 是 agent 角色，由 Requirements Analyst 模板承接；需求写入设计空间 Arche requirement 空间，位于 `requirements/<task-id>` 分支。评审通过后由 Merge Request Creator 创建到 `arche_branch` 的合并请求，人类审批合并后任务完成。它的完整链路是：

```text
work (analyst)
  → definition_review (definition_reviewer agent)
  → content_review (content_reviewer agent)
  → style_review (style_reviewer agent)
  → merge_request (merge_request_creator agent)
  → ended (result = completed)
```

每个 review stage 的 `rejected` 回到 `work`；Reviewer 用 `arche comment add` 写评审意见，Analyst 读取并解决后再提交。

`interaction_design` 走质量分级，而不是需求分析那种按维度分工的审查：Designer 在 `interaction/<task-id>` 分支写交互空间，L2..L5 Reviewer 逐级审查（第 N 级只要求做到第 N+1 级的质量，等级 0/1/2 时分别只有前 1/2/3 个审查者能打回），Finalizer 把交接写进 Issue，Merge Request Creator 创建到 `arche_branch` 的合并请求，人类 acceptor 在 `human_review` 审批。它的完整链路是：

```text
design (designer)
  → review_l2 (l2_reviewer) → review_l3 → review_l4 → review_l5
  → merge_request (merge_request_creator agent)
  → human_review (acceptor, human)
  → finalize (finalizer agent)
  → ended (result = completed)
```

每个 review 的 `rejected` 回到 `design`；`human_review` 的 `conflict` 进入 `conflict_resolution`（designer 解决后回到 `human_review`），两轮之间需要刷新合并请求。

上面这条 L2..L5 的审查阶梯（每级一个角色、三个操作 `approved`/`approved_with_comments`/`rejected` 与三条迁移）只在
`crates/domain/src/task/definition/reviews.rs` 声明一次，装配内置流程时展开进各定义；定义 JSON 只把入口 stage 指向
`review_l2`，并只在 `builtin::REVIEWED` 里声明两件事：打回回到哪个 stage、最后一级通过后交给哪个 stage。
加一级、改 `approved_with_comments` 的含义、改打回目标都只改这两处，不需要按工作流数逐份复制。

交互设计只覆盖有用户可见交互的功能；纯后台功能不建 Flow。Designer 在回到 `design` 后读取评论、修复根因并重新提交，用 `arche comment resolve` 逐条关闭已修复的评论。

需求设计迭代验收通过后，`requirements_iteration` 的 Verifier 不把 Issue 直接交给设计池，而是置为 `pooled(pool=interaction)`，要求先更新交互设计。`interaction_design_iteration` 验收后再交给 视觉设计池；`visual_design_iteration` 为每个交互元素补齐效果图后交给架构设计池；`architecture_design_iteration` 验收后交给详细设计池；`detailed_design_iteration` 验收后才交给开发池。这样变更总是经过需求设计 → 交互设计 → 视觉设计 → 架构设计 → 详细设计 → 开发的链路。

两个设计迭代都创建 `design` 子任务，通过 `input.design_scope` 区分：`architecture` 只处理系统边界、模块划分、层级和关键接口；`detailed` 在已合入架构下细化类、结构、函数、字段、状态机和局部实现约束。`design_baseline` 仍用于技术设计为空时建立基线。

## 执行方式：确定性代码优先

平台按“能用代码完成就不用 LLM”执行任务：

- **平台代码直接完成**：Task 状态机、阶段转移、子任务创建/等待、触发器防重叠、跳过人工审批、设计空间 MR 自动快进合入、Task Dispatcher 分配、Agent 生命周期管理。
- **确定性运行时（不调用 LLM）**：`code_develop:tester`、`code_develop:merger`、`code_develop:merge_request_creator`、`code_develop:finalizer`、`integration_test:finalizer`、`requirement_design:finalizer`、`requirement_design:merge_request_creator`、`interaction_design:finalizer`、`interaction_design:merge_request_creator`、`visual_design:finalizer`、`visual_design:merge_request_creator`、`architecture_design:finalizer`、`architecture_design:merge_request_creator`、`detailed_design:finalizer`、`detailed_design:merge_request_creator`、`requirements_iteration:dispatcher`、`requirements_iteration:verifier`、`interaction_design_iteration:dispatcher`、`interaction_design_iteration:verifier`、`visual_design_iteration:dispatcher`、`visual_design_iteration:verifier`、`architecture_design_iteration:dispatcher`、`architecture_design_iteration:verifier`、`detailed_design_iteration:dispatcher`、`detailed_design_iteration:verifier`、`design_iteration:dispatcher`、`design_iteration:verifier`、`development_iteration:dispatcher`、`development_iteration:verifier`、`test_iteration:dispatcher`、`test_iteration:verifier`、`code_summary_group:merger`、`design_consistency_maintenance:scanner`、`release:release_manager`、`release:verifier`、`release:deployer`、`release:observer`。这些运行时代码直接读取项目、执行 git/shell/scripts、操作 Issue/任务/MR、写任务评论并发送阶段操作。
- **混合运行时**：`design_consistency_maintenance:integrator` 的集成 MR 创建、最终合入和 clean up，`design_baseline:integrator` 的 cleanup，以及 `design` / `design_change` / `design_correction` 审查者的 cleanup 阶段由代码完成；同一角色的设计内容审查、冲突解决等判断阶段仍走 LLM。
- **已有确定性控制流程**：`code_summary_group:summarizer`、`design_baseline:architect` 使用专用图运行时，按固定步骤执行；内容判断仍可能调用模型。
- **需要 LLM 的环节**：目标澄清、需求/交互/UI/架构/详细设计写作与评审、测试计划与测试报告、代码实现与代码评审、分诊、代码/设计检查、反馈审计与汇总、发布风险审批，以及各类 merge conflict 的语义解决。这些环节需要理解、创作、审查或权衡，不能仅靠固定命令完成。
- **人类负责审批**：所有 `kind = human` 的角色只做批准/拒绝；跳过审批开启后由平台代码自动通过，不调用 LLM。

新增或修改 workflow 时，机械步骤应优先实现为确定性运行时或平台操作；只有确实需要判断的步骤才绑定 LLM Agent。

## 修改内置流程

- **发布新版本**：平台管理员在「流程」页创建平台流程或编辑已有平台流程，发布后项目创建和新的子 Task 使用新版本；已有 Task 不受影响。
- **改内置定义会发生什么**：`seed_builtin_workflows` 发现嵌入的定义与最新已发布版本的 body 不同时，**发布一个新版本**（`max(version)+1`），已发布的旧版本（含 v1）原样保留，`PostgresWorkflowCatalog::pinned` 对旧版本的缓存因此仍然有效。所以直接改 `crates/domain/src/task/definitions/*.json` 不会改写线上已有的任何版本：pin 到旧版本的任务继续跑旧 AST，新建任务拿到新版本。需要让存量任务换语义时，必须显式迁移它们的 pin。
- **会拒绝启动的两种情况**：内置 id 已被账户定义占用，以及已有 Task pin 的 `(workflow, version)` 找不到已发布版本。二者都与 body 是否变化无关；出现时按错误信息处理对应数据（解除占用，或发布缺失版本 / 修正任务的 pin）。
- 新增内置流程需要同时更新 `definitions/`、`builtin.rs` 的 `SOURCES` 和文档；`builtin_workflows()` 在启动与测试里断言内置目录校验无 error。

## Issue 分诊与变更闭环

Issue 是问题的唯一记录。创建议题只写 Issue 本身（`IssueService::create` 只发
`IssueCreated` 事件），不创建任何 Task；分诊是一个独立入口：`POST /api/v1/issues/{id}/triage`
（取活用 `GET /api/v1/issues/triage-batch`），由每个项目在启动时确保的那条常驻
`triage` 任务（`services/control-plane/src/main.rs` 为一个项目里没有未完成 `triage` 任务时创建它）从池里领取
pooled Issue。`issue_triage` 是已停用的流程，只在历史任务上存在。分诊智能体读取 Issue、
代码和设计证据，判断是代码缺陷、设计缺陷、需求缺陷、测试缺陷、重复、不是问题或需要补充信息。

- 纯代码问题：创建 `code_develop` 任务，input 包含 `issue_id`、`code_branch` 和 `fix_plan`；
- 设计问题：按顺序创建 `design_change` 和依赖它的 `code_develop`；
- 不需要修改：写分诊报告，建议拒绝或补充信息，由人类处置。

`design_change` 经过 `analysis → design → design_review`，设计修改直接提交到设计空间 `main` 分支。`code_develop` 经过 `develop → test → merge_request → review_l2..l5 → human_review → merge → finalize → cleanup`，代码在 `code/<task-id>` 分支开发（分支名由 `code/` 前缀加 task id 拼出，一个 Issue 可能对应多个任务），Git MR 评审和测试通过后合入目标分支，并把 Issue 推进到 `resolved`。

## 代码检查任务

每个检查类型都是从 `POST /api/v1/projects/{project}/inspections`（JSON 接口，需要项目贡献权限）启动的独立任务，
MCP/REST 客户端直接调这个接口；控制台上还没有对应的检查表单（`create_inspection_form` 这条 HTML 路由没有页面入口）。每类检查使用自己的角色和智能体：

| 流程 | 角色 | 检查重点 |
|---|---|---|
| `style_inspection` | `style_inspector` | 命名、格式、惯例、可读性 |
| `logic_inspection` | `logic_inspector` | 正确性、边界、错误处理、并发、资源 |
| `cohesion_inspection` | `cohesion_inspector` | 内聚性、耦合度、职责边界 |
| `consistency_inspection` | `consistency_inspector` | 代码与设计空间的一致性 |
| `design_inspection` | `design_inspector` | 设计文档、系统/模块边界、接口、依赖 |

检查智能体不修改代码或设计；发现问题通过 `issue_create` 上报。Issues 进入项目池，由常驻的 `triage` 任务领取并分诊（`issue_triage` 流程已停用），再由分诊智能体决定生成设计或开发任务。

## 软件开发根流程

内置流程里唯一被列为根流程的是 `software_development`（`ENABLED_ROOT_WORKFLOWS`，
`crates/domain/src/task/definition/builtin.rs`）：项目根任务的候选列表 `root_candidates` 按这份清单
过滤，控制台与 CLI 的根流程下拉也只列它。`maintenance_development` 和 `autonomous_software_development`
都不在这份清单里：前者只把 `triage` 子任务拉起来后长期停在 `running`，用于已经进入维护期的项目
（项目创建只要求 `root_workflow_id` 解析到一个已发布版本，所以它仍可被显式指定，但不会被列出来）；
后者和 `project` 一样是早期生命周期的第二份定义，已停用（`DISABLED_WORKFLOWS`），只为历史任务的
pinned 版本保留。

根流程没有 `setup` 阶段，也没有 `project_setup` 智能体：项目创建时根任务与项目在同一个事务里插入
（`insert_with_root`），`Created` 事件直接在唯一的 `running` 阶段求值——`created` 先
`set_state: in_progress`，再创建八个子任务（七个长期迭代——需求设计、交互设计、视觉设计、架构设计、
详细设计、开发、测试——加一个分诊），`task.created` 事件另外创建一条“项目澄清”Issue。此后根任务长期
停在 `running`：没有 operation、没有 transition，也没有出口。

“日常检查”触发器不是根任务创建的，它由控制面启动时确保：`services/control-plane/src/main.rs` 对每个
项目调用 `TriggerService::ensure_daily_check`（`crates/app/src/trigger.rs`），缺触发器时按下面的默认值
插入，已有 workflow 为 `daily_check` 的触发器则复用（把系统默认的名称/描述/标题模板升级到当前文案，
项目自定义过的不动）：

```json
{
  "name": "日常检查",
  "workflow_id": "daily_check",
  "schedule": "daily@09:00",
  "input": {}
}
```

用户也可以在项目页手动运行日常检查。

`daily_check` 由触发器创建，`audits` 阶段一次性并行创建四个子任务：

1. `requirements_audit`：需求设计检查；
2. `design_audit`：技术设计检查；
3. `code_audit`：代码检查；
4. `test_audit`：日常测试。

四个子任务全部结束后进入 `synthesis` 阶段，由汇总智能体（`daily_check:synthesizer`，提示词与 `feedback_cycle`
共用 `FEEDBACK_SYNTHESIS_PROMPT`）读取所有子任务评论，去重、归并并把后续工作分流到需求池/交互池/视觉池/
架构设计池/详细设计池/开发池/测试池（七个池：requirements、interaction、visual、architecture_design、
detailed_design、development、tests）。

`audits` 的出口只等活跃审计子任务结束，不要求 `count_failed_children(...) == 0`：任一审计失败（`failed`，
或 `completed` 且 result 不是 `completed`，例如 `abandoned`）都会把 `failed` 计数带到 `synthesis`，由它把
本轮结果写成 `failed`，不会把任务停在无人可操作的阶段。

`synthesis` 的出口是 `synthesized`（汇总智能体已发出本轮结论）且没有活跃审计子任务：`failed` 的子任务不是
活跃子任务，所以它不会挡住收尾。维护者可以在本轮结束前 `retry` 那个失败的审计（平台对这个状态提供的正是
`retry`），此时审计变成 `in_progress`；完成闸门不允许父任务带着运行中的子任务收尾，所以 `synthesized` 只
记下「汇总已做」，阶段先等审计结束。`synthesis` 声明了 `child.state_changed` 事件，审计在重试后结束
（`failed` 或 `completed`）时阶段重新判定并随即收尾，不需要人工补发 `synthesized`，也不会停在没有人能推动
的中间态。本轮结论仍是 `audits` 阶段记录的结果：`failed > 0` 时报 `failed`，重试后才通过的审计不会把结论
改回 `completed`，它的新评论也不在本轮汇总的输入里。

失败的审计子任务留在子任务列表里：本轮以 `failed` 结束时完成闸门允许带着 `failed` 子任务收尾，此后父任务
已 `Completed`，它的 `child.state_changed` 会在运行期的终态短路处被丢弃，`retry` 该子任务不会改变本轮结果、
也不会重开一轮；触发器只按本轮任务的状态判断是否开新一轮，同样不看这些子任务。`failed` 的审计子任务因此
必须由维护者处置——在轮次结束前 `retry`（本轮会等它结束再收尾，见上），或在本轮结束后 `abandon`（`failed`
不是终态，不处置就会一直留在任务列表里）。`completed` 且 result 不是 `completed` 的审计（例如
`abandoned`）按失败计入本轮结果，但它在结束前就已经被处置过，不需要再 `abandon`。

`feedback_cycle` 的 `audits`/`synthesis` 是同一套定义，处置方式相同。`feedback_cycle` 仍是包含产品试用审计
的五维反馈流程。

触发器在创建任务前检查自己上一轮的任务：只要该任务还不是 `Completed`（包括 `Pending`、`InProgress` 和待重试的 `Failed`），本轮就跳过，避免同一触发器重叠运行。

七个迭代不使用触发器。控制平面在 Issue 进入对应池时确保该池只有一个活动迭代任务
（`ensure_iteration_task` 按 workflow 列出全部历史、取最新一条 `state != Completed` 的任务，所以
`Failed` 也算活动任务），三种状态各有一支：

- 不存在：创建一条迭代任务；
- `waiting`：发送 `waiting:work_arrived` 唤醒（唤醒只认这个阶段名）；
- `Failed`：池不再被分派。控制平面把这条任务当成活动任务，既不新建迭代任务、也不会唤醒它——唤醒分支
  只在 `stage == waiting` 时触发，而且 `authorize_operation` 对 `Failed` 任务一律拒绝（`task is
  failed; retry or abandon it`），所以即使任务停在 `waiting`，`waiting:work_arrived` 也发不进去（对账
  每轮会打一条 `cannot wake waiting iteration` 的 warn）。整个池（含此后新进的 Issue）就停在原地，
  直到有人处理这条任务。恢复动作是维护者先修掉阻塞原因，再对这条迭代任务 `retry`；不想继续这一轮就对
  它 `abandon`（池恢复后控制平面会新建一条迭代任务）。
- 池空：任务保持 InProgress 等待。

任务怎么进入 `Failed`、`retry` 之后从哪继续，八份迭代定义（上面七个池迭代加 `design_iteration`）是同一副
骨架，两条失败出口都成立：

- 连续三轮验证阻塞：`verify` 的 `blocked` 操作把 task 变量 `blocked_rounds`（`reset_on_retry: true`，初始
  0）加一，并按该操作的说明把本批 Issue 退回对应池；`ready` 把它清零。正因为它是 task 变量，累计的轮次
  能跨 `waiting` / `dispatch` 保留到下一次 `verify`。第三次 `blocked` 时 `verify` 的
  `blocked_rounds >= 3` 转移先执行 `result = 'failed'`，再进入 `failed` stage。八份定义都声明了这条
  `failed`：没有 active role、没有 operation、没有 transition，只有 `retry_to: dispatch`；进入它就是置任务
  `Failed`（`WorkflowStage::is_failure_stage`，`enter_stage` 据此 `set_state(TaskState::Failed)`），stage
  本身没有别的动作——退回池是 verifier 发 `blocked` 时按该操作的说明做的，不是 `failed` 的动作。
- 平台 `failed` 操作：`dispatch`、`waiting`、`verify` 都声明了 active role（`dispatcher` / `verifier`）、
  都不声明 `failed` operation，这三个 stage 里任一活跃角色发 `failed` 都走平台分支，任务 `Failed` 而 stage
  不变；`working` 没有 active role，没有角色能在那里报失败。

两条出口的 `retry` 共用一套变量语义：`begin_retried_round` 先清 `result` 与声明了 `reset_on_retry` 的
task 变量（于是 `blocked_rounds` 归零）；随后是 `enter_stage` 按声明重建目标 stage 的变量（有 `retry_to`
的分支），或 `reset_stage_variables` 就地重建当前 stage 的变量（没有 `retry_to` 的分支）；任务回到
`in_progress` 后对该 stage 求值一次（`Reevaluate`）。stage 变量是每轮状态（`attempted`、`woken`、
`outcome` / `ready` / `blocked`，以及七份定义里的 `no_work`），重入即按声明重建，上一轮的残留不会被带进
新轮；task 变量只有声明了 `reset_on_retry` 的才清。

- 从 `failed` stage `retry`：`retry_to: dispatch`，新一轮从 `dispatch` 开始，`dispatcher` 重新激活。求值
  时池里仍有活动子任务就按 `count_active_children(...) > 0` 直接进 `working`；否则 `attempted` 与
  `no_work` 都是 false，没有转移可用，任务停在 `dispatch` 等 dispatcher 重新发 `dispatched` /
  `nothing`——上一轮退回池的 Issue 正是它这一轮要重新分派的。
- 平台失败后 `retry`：没有 `retry_to` 可进，落在原 stage，就地重建该 stage 的变量后求值一次：
  - 停在 `verify`：`outcome` 清空（`development_iteration` 用的是 `ready` / `blocked` 两个 bool），没有转移
    可用，verifier 重新发 `ready` / `blocked`——发 `blocked` 回到 `waiting`，池在下一次有新 Issue 时被唤醒；
    发 `ready` 直接回到 `dispatch`。
  - 停在 `dispatch`：`attempted` 与 `no_work` 都是 stage 变量，重建后都是 false，没有转移可用，任务留在
    `dispatch` 等 dispatcher 重新发 `dispatched` / `nothing`。唯一的例外是 `test_iteration`：它的 `no_work`
    声明在顶层 task `vars`、没有 `reset_on_retry`（`definitions/test_iteration.json`），`retry` 不清它；若
    上一轮发过 `nothing`，求值会立刻按 `no_work` 那条转移进 `waiting`。
  - 停在 `waiting`：`woken` 清空，求值不产生转移，任务在 `waiting` 等控制平面的 `waiting:work_arrived`
    ——此时 state 已不是 `Failed`，`authorize_operation` 不再拒绝。

八份定义除上述共同骨架外只在这些细节上有别：`development_iteration` 的 `verify` 用 `blocked` 而非 `outcome`
判阻塞；`test_iteration` 的 `no_work` 是 task 变量（见上）；`interaction_design_iteration` /
`visual_design_iteration` 的 `waiting` 多一条 `woken and count_active_children(...) > 0 → working`；
`development_iteration` / `test_iteration` 的 `dispatch` 多一条
`attempted and count_active_children(...) > 0 → working`。失败出口与 `retry` 语义在八份定义里没有差别：
没有哪个池缺少 `failed` 出口或 `blocked_rounds` 预算。

控制平面监听 `foundry_issue_changes`，并提供 30 秒对账作为通知丢失的兜底。
