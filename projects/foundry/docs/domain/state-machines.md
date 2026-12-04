# 状态机

状态机是流程约束的第一层。它回答“这个转换是否存在”；策略引擎回答“这个 actor 是否可以做”。两者都通过，转换才会发生。

## Issue

实现见 `crates/domain/src/issue.rs` 的 `IssueStatus`（7 个状态）与 `IssueStatus::allowed_transitions`。

主路径（只示意最常见的走向，完整边以下面的表与 `allowed_transitions` 为准）：

```
Open ──► Pooled ──► InProgress ──► Resolved ──► Closed
```

主路径之外的边同样存在，重开与退回都在其中（`Rejected`、`Duplicate`、`Closed` 都能重开，
`Resolved` 能退回 `InProgress`，`Pooled` 能换池或退回 `Open`）：

```
Open      ──► InProgress / Resolved / Rejected / Duplicate
Pooled    ──► Pooled（换池）/ Open / Resolved / Rejected / Duplicate
InProgress──► Pooled / Rejected
Resolved  ──► InProgress
Closed / Rejected / Duplicate ──► Open
```

| From | To |
|---|---|
| Open | Pooled, InProgress, Resolved, Rejected, Duplicate |
| Pooled | Pooled, InProgress, Open, Resolved, Rejected, Duplicate |
| InProgress | Pooled, Resolved, Rejected |
| Resolved | Closed, InProgress |
| Closed | Open |
| Rejected | Open |
| Duplicate | Open |

额外证据要求：

- `Resolved` / `Rejected` 必须提供 `resolution` 说明。
- `Duplicate` 必须提供 `duplicate_of`。
- 只有 `Resolved` 可以进入 `Closed`。
- 进入 `Pooled` 必须提供 `pool`（`IssuePool`：architecture_design / detailed_design /
  development / interaction / requirements / tests / visual；`design` 池随 0069 停用迭代、由 0085
  改写存量行并从枚举里移除，入池会因为无法解析而被拒绝）；`Pooled → Pooled` 用它换池。
  离开 `Pooled` 时 pool 必须为空（数据库约束，见 `migrations/0062_issue_pools.sql`）。
- Bug 在创建时必须提供 `severity`。
- 分诊是独立一步，不在创建时完成：`IssueTriage`（`root_cause` / `decision` 必填）通过
  `POST /api/v1/issues/{id}/triage`（取活用 `GET /api/v1/issues/triage-batch`）写入，由项目里
  常驻的 `triage` 工作流执行；`issue_triage` 流程已停用（`DISABLED_WORKFLOWS`），只为历史任务
  保留 pinned 版本。创建时可以带 `pool` 直接进入 `Pooled`，否则停在 `Open` 等分诊。

## Task

实现见 `crates/domain/src/task/model.rs` 的 `TaskState`。任务状态只有四个值，阶段（stage）是
workflow 中的字符串，两者刻意分开：

| State | 含义 | 如何离开 |
|---|---|---|
| `pending` | 尚未开始 | `start`（保留操作）→ `in_progress` |
| `in_progress` | 当前 stage 正在推进 | 阶段动作发操作；`failed` 进入可重试失败；`abandon`（以 `abandoned` 完成） |
| `failed` | 当前 stage 未能完成，保留 stage | `retry`（重入当前 stage 的 `retry_to`，清空 `result`、把声明了 `reset_on_retry` 的进度计数置回初始值，并立刻求值一次 transition；没有 `retry_to` 时留在原 stage，stage 变量同样按声明重新初始化后再求值一次）/ `abandon`（以 `abandoned` 完成） |
| `completed` | 终态；`result` 说明结果（`completed` / `approved` / `abandoned` 等） | — |

`retry` 只对 `failed` 的任务有效，重入的目标必须是一个能推进的 stage：`retry_to` 指向「进入即失败」的
stage（失败 stage，或 `created` 里 `set_state: failed` 的 stage；旧版本发布的定义可能如此）时，进入的
那一次已经判定失败，任务保持 `failed`，不会变成「停在空 stage 的 `in_progress`」；新定义在发布时就被
`retry_to_failure_stage` 拒绝。

`abandon`（`POST /tasks/{id}/abandon`，控制台「放弃任务」）是卡住的活跃任务的人工出口，所以
`in_progress` 也能用它离开。完成前仍然要求没有「在跑」的子任务：`pending` / `in_progress` 的子任务
会让 `abandon` 以 `ChildrenNotCompleted` 拒绝，只有已经 `failed` 的子任务被豁免（`failed` 不是终态，
放弃卡住的父任务时它不可能先变成 `completed`）。失败出口（`result` 为 `failed` / `infeasible` /
`obsolete`）是同一口径：豁免的是「已经失败」的那个子任务，`pending` / `in_progress` 的子任务照样让
`complete_task` 以 `ChildrenNotCompleted` 拒绝——失败出口是因为已经发生的失败才成立，不是从还在跑的
子任务下面收尾的出口。

依赖与子任务同一口径：`pending` / `in_progress` 的依赖让完成以 `DependencyBlocked` 拒绝，而停在
`failed` 的依赖在 `result` 为 `failed` / `infeasible` / `obsolete` / `abandoned` 时被豁免——否则串行
链条里「依赖失败」既不能开工（`start` 仍然拒绝），也不能放弃（`abandon` 原本走同一处闸门），会把整条链
锁在 `pending`。实现见 `crates/domain/src/task/workflow.rs` 的 `complete`。

`Blocked` / `Ready` / `Running` / `Failed` / `Closed` 只是只读调度视图
`TaskDispatchState`，由 `TaskState` 与依赖是否就绪派生，不能由工作流设置。`review_l2` 之类是
stage 名，不是任务状态。

## （设计目标）DesignDoc / ADR / Contract

以下三节是 RFC 0012 的设计目标，**仓库里没有对应实现**：`crates/domain/src/lib.rs` 没有
`document` 模块，也没有 DesignDoc / ADR / Contract 的聚合或状态枚举，`crates/api-http` 没有对应
端点。当前架构与设计内容以 Arche `technical` 空间的对象承载。保留在这里只是为了说明 RFC 0012
的目标状态。

### DesignDoc

| From | To |
|---|---|
| Draft | InReview, Superseded |
| InReview | Accepted, Draft, Superseded |
| Accepted | Superseded |
| Superseded | — |

接受前必须填写 context、decision、tradeoffs，且 `open_questions` 为空。

### ADR

| From | To |
|---|---|
| Proposed | Accepted, Rejected |
| Accepted | Superseded, Deprecated |
| Rejected / Superseded / Deprecated | — |

已接受的 ADR 不修改；纠正通过新的 ADR 标记 `supersedes`。

### Contract

| From | To |
|---|---|
| Draft | Active, Deprecated |
| Active | Deprecated |
| Deprecated | — |

## Decision（设计目标，未实现）

`decisions` 表与 Decision 聚合已由 `migrations/0075_drop_decisions_and_links.sql` 删除
（它从来没有仓储、用例、路由或事件生产者），`crates/domain/src/lib.rs` 里也没有
`decision` 模块。RFC 0008/0009 里的 `Open → Decided → Reopened/Superseded` 只是设计目标，
本文不再把它列为现行状态机；决策结论目前写进议题处置、任务结果或设计文档，理由与证据用评论记录。

## Account

| From | To |
|---|---|
| Active | Suspended |
| Suspended | Active |

系统必须保留至少一个 Active 的 `admin`。停用账户会使其所有会话立即失效。

## Session

| From | To |
|---|---|
| Active | Expired（超过 `expires_at`） |
| Active | Revoked（显式登出） |
| Expired / Revoked | — |

只有 Active 且未过期的会话能解析出账户。

## Project

| From | To |
|---|---|
| Active | Archived |
| Archived | Active |

归档项目只读：不能添加/移除成员、改角色、修改项目、创建或推进 Issue / Requirement。成员角色只能在 Active 项目中修改。

成员角色偏序：`Viewer < Member < Maintainer < Owner`。

下表按**人类账号**的项目角色判定。Agent 账号的处置权限不看项目角色：它是项目成员即可
（`agent_may_advance`，`crates/api-http/src/routes.rs`），详见本节末尾「两个入口的项目角色检查
并不相同」。也就是说把项目智能体降为 `viewer` 不会让它变成只读；需要限制它时，停用/移出成员
或改它的工具集，而不是降级角色。

| 动作 | Viewer | Member | Maintainer | Owner | 全局 Admin |
|---|---|---|---|---|---|
| 读取项目对象 | ✅ | ✅ | ✅ | ✅ | ✅ |
| 创建 Issue、评论 | ❌ | ✅ | ✅ | ✅ | ✅ |
| 处置 Issue | ❌ | ❌ | ✅ | ✅ | ✅ |
| 修改项目、管理成员 | ❌ | ❌ | ❌ | ✅ | ✅ |

## 默认权限矩阵（DemoPolicy）

| 动作 | Human | Agent | System |
|---|---|---|---|
| 创建议题 / 评论 | ✅ | ✅ | ❌ |
| Open → Pooled | ✅ | ✅ | ❌ |
| Pooled → InProgress | ✅ | ✅ | ❌ |
| Open → InProgress | ✅ | ✅ | ❌ |
| Open / InProgress → Resolved | ✅ | ✅ | ❌ |
| InProgress → Pooled（退回池） | ✅ | ✅ | ❌ |
| Open / Pooled / InProgress → Duplicate | ✅ | ✅ | ❌ |
| Resolved → Closed | ✅ | ✅ | ❌ |
| 任意 → Rejected | ✅ | ❌ | ❌ |
| Closed / Rejected / Duplicate → Open | ✅ | ❌ | ❌ |

这张表逐行对应 `crates/adapters/policy/src/lib.rs` 的 `agent_issue_transition_allowed`：智能体可以
领取、分池、处理、关闭已解决的议题与标记重复，但不能拒绝或重开。

这张表是 `crates/adapters/policy` 中的演示策略，生产环境应替换为 OPA/Cedar 策略，并把“谁有权批准”绑定到项目角色、风险等级和变更影响面。

请求必须先通过项目角色检查，再进入这张策略表；两层都通过才执行转换。两个入口的项目角色检查并不相同：

- 控制台表单 `transition_issue_form` 要求 `session.can_dispose()`（`maintainer` 及以上，`crates/api-http/src/routes.rs`），所以 `viewer`/`member` 角色的人在页面上做不了任何处置；
- JSON 接口 `POST /api/v1/issues/{id}/transitions` 对「项目成员 agent」走 `agent_may_advance`（账号是 agent 且是项目成员，不看项目角色），因此 viewer/member 角色的项目智能体在 API 上可以完成 `Open → Pooled`、`Pooled → InProgress`、`InProgress → Resolved`、`Resolved → Closed`、`→ Duplicate` 等转换；
- 两层之后的 `DemoPolicy` 对智能体只硬拒 `→ Rejected` 与重开（`agent_issue_transition_allowed`：`Resolved → Closed` 允许，`任意 → Rejected` 禁止），全局 admin 只覆盖项目角色检查，不会绕过 DemoPolicy 的业务限制。

## 生命周期对象状态机（设计稿，RFC 0008–0019）

以下状态机是设计目标，不是当前实现。详细字段、门禁和 API 见对应 RFC。

### Artifact

| From | To |
|---|---|
| Draft | Active, Archived |
| Active | Approved, Superseded, Archived |
| Approved | Superseded, Archived |
| Superseded | Archived |
| Archived | — |

版本不可变；变更产生新版本。

### Baseline

| From | To |
|---|---|
| Draft | Approved, Cancelled |
| Approved | Superseded |
| Superseded | — |
| Cancelled | — |

批准后不可变；变更产生新基线。

### ChangeRequest

| From | To |
|---|---|
| Draft | ImpactAnalysis, Cancelled |
| ImpactAnalysis | Review, Cancelled |
| Review | Approved, Rejected |
| Approved | Implementing, Cancelled |
| Implementing | Verifying |
| Verifying | Closed, Implementing |
| Rejected / Cancelled / Closed | — |

紧急变更允许 `Draft → Implementing`，但必须在期限内补齐影响分析和批准。

### Release

| From | To |
|---|---|
| Planned | Candidate, Cancelled |
| Candidate | Verifying, Cancelled |
| Verifying | Approved, Rejected |
| Approved | Deploying, Cancelled |
| Deploying | Deployed, RolledBack |
| Deployed | Observing |
| Observing | Completed, RolledBack |
| RolledBack | Candidate, Cancelled |
| Completed / Cancelled | — |

部署完成不等于发布完成；必须通过观察期。

### Deployment

| From | To |
|---|---|
| Pending | Running, Cancelled |
| Running | Succeeded, Failed |
| Failed | RolledBack |
| Succeeded | RolledBack |
| RolledBack | — |

回滚产生新的 Deployment 记录，不覆盖旧记录。

### Review

| From | To |
|---|---|
| Pending | InReview, Dismissed |
| InReview | ChangesRequested, Approved, Dismissed |
| ChangesRequested | InReview |
| Approved / Dismissed | — |

### TestRun

| From | To |
|---|---|
| Queued | Running, Cancelled |
| Running | Passed, Failed, Error, Cancelled |
| Passed / Failed / Error / Cancelled | — |

重跑产生新 TestRun，不覆盖旧结果。

### AgentVersion

| From | To |
|---|---|
| Draft | Evaluating, Rejected |
| Evaluating | Active, Rejected |
| Active | Deprecated |
| Deprecated | Retired, Active（回退） |
| Rejected / Retired | — |

`Active` 需要评测通过和批准；降级/回退写入事件日志。

### ArchitectureBaseline

| From | To |
|---|---|
| Draft | Active, Cancelled |
| Active | Superseded |
| Superseded / Cancelled | — |

同一项目最多一个 `Active` 架构基线。

### Opportunity

| From | To |
|---|---|
| New | Assessed, Rejected |
| Assessed | Selected, Deferred, Rejected |
| Selected | Superseded |
| Deferred | Assessed, Selected, Rejected |
| Rejected / Superseded | — |

### KnowledgeItem

| From | To |
|---|---|
| Draft | InReview, Superseded |
| InReview | Approved, Draft, Rejected |
| Approved | Stale, Superseded |
| Stale | InReview, Superseded |
| Rejected / Superseded | — |

`canonical` 知识必须经过 InReview → Approved。

### RiskRegister / RiskAcceptance

| From | To |
|---|---|
| Open | Mitigated, Accepted, Closed |
| Mitigated | Closed, Open |
| Accepted | Expired, Revoked, Closed |
| Expired | Open（复审） |
| Revoked / Closed | — |

风险接受有期限；到期自动复审。

### Policy

| From | To |
|---|---|
| Draft | Active, Rejected |
| Active | Deprecated |
| Deprecated | — |

策略变更产生新版本；旧版本保留用于审计。
