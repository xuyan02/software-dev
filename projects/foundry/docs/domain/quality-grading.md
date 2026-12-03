# 质量分级机制

本文定义 Foundry 的质量分级、分级审查、等级提升和环节交接机制。

## 1. 目的

质量分级不是为了给项目打分，而是为了给每个环节一个明确的停止条件：

- 先让下一环节能开始；
- 再逐步提高本环节质量；
- 不能为了追求本环节的完美而无限阻塞后续环节。

质量等级是累积成熟度，不是缺陷数量。

## 2. 五个等级

等级只有 L1–L5，没有 L0。

| 等级 | 含义 |
|---|---|
| L1 | 最低等级；未开始、不可用，或只有零散产物 |
| L2 | 基础可用；下一环节可以开始 |
| L3 | 主路径覆盖；核心用户任务可以走通 |
| L4 | 完备；绝大多数功能和大部分非基本环节已覆盖 |
| L5 | 文风/表达/实现质量达到要求 |

存储约定：

```text
0 = L1
1 = L2
2 = L3
3 = L4
4 = L5
```

未评估的项目存 `0`，等价于 L1。

等级是累积的：

```text
L3 成立意味着 L1、L2 也成立。
```

## 3. 七个环节

```text
需求设计
交互设计
视觉设计
架构设计
详细设计
代码
产品
```

前六个环节使用分级 reviewer。产品是最后一个环节，使用四个顺序测试直接评价软件质量。

## 4. 四个 Reviewer

前六个环节都使用四个 reviewer：

```text
Reviewer 1 -> L2 基础可用性
Reviewer 2 -> L3 主路径覆盖
Reviewer 3 -> L4 完备性
Reviewer 4 -> L5 文风/风格
```

L1 是初始状态，没有 reviewer。

### 4.1 需求、交互、视觉、架构、详细

| Reviewer | 职责 |
|---|---|
| L2 | 基础可用性：产物是否合法、能否被下一环节开始使用 |
| L3 | 主路径覆盖：核心用户任务或核心流程是否完整走通 |
| L4 | 完备性：反复检查每个对象的描述，是否遗漏关联对象、状态、分支、约束 |
| L5 | 文风：语言、术语、命名、表达是否准确一致 |

### 4.2 代码

| Reviewer | 职责 |
|---|---|
| L2 | 基础可用性：能构建、能启动、一个完整路径能跑通 |
| L3 | 主路径覆盖：基本功能实现，主用户旅程端到端可用 |
| L4 | 完备性与实现质量：功能齐全，每个函数的实现最简、内聚、边界清晰、错误可控 |
| L5 | 代码风格、命名风格、注释风格 |

### 4.3 产品

产品不运行 reviewer，运行四个顺序测试：

```text
L2 测试：安装/启动 + 一个主任务
L3 测试：基本功能端到端
L4 测试：全部功能 + 错误/边界/回归
L5 测试：性能、体验、可访问性、稳定性、几乎无缺陷
```

## 5. 任务流程

前五个设计环节以 `design` 作为工作阶段，代码环节以 `develop` 作为工作阶段。工作阶段完成后，四个 reviewer 全部依次运行：

```text
design
  -> review_l2
  -> review_l3
  -> review_l4
  -> review_l5
  -> merge_request
  -> human_review
  -> finalize
  -> ended
```

每个环节都有 `human_review`：人类批准合并请求后直接合入。合入成功后才进入 `finalize`，由 finalizer 写质量等级和下游议题。合入失败时：

```text
human_review
  -> conflict_resolution
  -> human_review
```

代码环节不使用 `design` 作为工作阶段名，也不使用 `CodeDesignAgent`；对应智能体为 `CodeDevelopAgent`。

代码环节的测试成本低于 LLM reviewer，因此先运行确定性测试，再进入 reviewer：

```text
develop
  -> test
  -> merge_request
  -> review_l2
  -> review_l3
  -> review_l4
  -> review_l5
  -> human_review
  -> merge
  -> finalize
  -> cleanup
  -> ended
```

代码环节的 `human_review` 同样是人类批准合并请求，批准后立即执行确定性合入；合入失败进入 `conflict_resolution`，解决后再次进入 `human_review`。合入成功后才由 finalizer 写代码质量等级和下游议题。

测试失败直接回到 `develop`，不进入 reviewer。测试通过后，reviewer 结合构建、测试和运行证据审查代码。

不跳 reviewer，不读取下一环节等级。

质量是项目属性，不是任务属性。任务 input 不记录质量等级。

需要等级时，工作智能体和决策节点调用：

```json
{"action": "quality_get"}
```

读取项目当前七项等级。

为了本次审查轮次内的阻断预算不漂移，决策节点在本轮开始时读取一次当前等级，并保存在运行时上下文里，仅用于本次轮次；不写入任务 input。

```text
blocking_reviewers = min(4, current_quality_level + 1)
```

## 6. 阻断规则

reviewer 只负责写评论，不负责决定是否打回。是否打回由确定性的决策节点判断。

reviewer 序号为 1–4。

```text
reviewer 有评论 && reviewer_index <= blocking_reviewers
  -> rejected，回到 design

reviewer 有评论 && reviewer_index > blocking_reviewers
  -> approved_with_comments，继续下一个 reviewer

reviewer 无评论
  -> approved，继续下一个 reviewer
```

示例：

```text
当前 L1（存储 0）: blocking_reviewers = 1
  只有 L2 reviewer 的评论会打回；
  L3/L4/L5 的评论照常写，但不打回。

当前 L2（存储 1）: blocking_reviewers = 2
  L2/L3 reviewer 可以打回；
  L4/L5 reviewer 只评论，不打回。

当前 L4/L5: blocking_reviewers = 4
  四个 reviewer 都可以打回。
```

打回后：

- 回到 `design`；
- 重新提交后从 `review_l2` 重新开始；
- 不向下一个环节交 Issue；
- 不创建“处理审查评论”的 Issue，因为同一任务会继续处理。

## 7. 等级提升

等级按“连续无评论的前缀”提升。

```text
candidate = 本轮开始时读取的项目等级
prefix_clean = true

for reviewer in 1..=4:
    if reviewer 有评论:
        prefix_clean = false
    else if prefix_clean:
        candidate = max(candidate, reviewer_index)
```

reviewer 序号对应存储等级：

```text
reviewer 1 无评论 -> candidate 至少 1（L2）
reviewer 2 无评论 -> candidate 至少 2（L3）
reviewer 3 无评论 -> candidate 至少 3（L4）
reviewer 4 无评论 -> candidate 至少 4（L5）
```

如果 reviewer 2 有评论，reviewer 3/4 即使无评论，也不能把等级提到 L4，因为 L3 没有通过。

等级只能上升，不能下降：

```text
final_level = max(project_current_level, candidate)
```

### 7.1 生效时机

等级不是 reviewer 一通过就写项目档案。变更合入后才生效：

```text
reviewer 通过 -> 记录任务候选等级
变更合入 -> 项目等级 = max(当前等级, 候选等级)
```

审查通过但未合入、被打回、或 MR 未合并的变更，不改变项目等级。

## 8. 评论和议题分流

### 8.1 正常完成

四个 reviewer 跑完且没有触发打回后：

1. 向下一个环节的池子提交 Issue；
2. 如果存在任何 open 评论，向本环节的池子追加一个 Issue：
   ```text
   标题：处理本轮审查评论：<任务标题>
   内容：open 评论、对应 reviewer 等级、需要处理的事项
   ```
3. 变更合入后，按候选等级提升项目质量等级。

### 8.2 超出阻断预算的评论

- 不阻止任务完成；
- 不提升对应 reviewer 及之后的等级；
- 完成后在本环节池创建评论处理 Issue；
- 下一个环节仍可继续。

### 8.3 被打回

- 不向下一个环节交 Issue；
- 不创建评论处理 Issue；
- 任务继续 `design -> review_l2 ...`。

### 8.4 评论的分支隔离

Arche 评论按分支保存，`main` 主分支不带审查评论。

每个质量环节任务创建自己的任务分支，分支前缀来自该环节 `StageSpec` 的 `branch_prefix`
（`crates/agent-runtime/src/<环节>_quality.rs`）：

```text
需求设计：requirements/<task-id>
交互设计：interaction/<task-id>
视觉设计：visual/<task-id>
架构设计：architecture/<task-id>
详细设计：detail/<task-id>
代码：code/<task-id>
```

前五个设计环节的审查评论写在 Arche 分支评论上：评论记录带有 `branch`，`arche comment list`
默认只返回当前分支的评论。因此每个设计环节只需要：

```bash
arche comment list --open
arche comment list --subtree <target> --open
```

当前分支上的 open 评论就是本环节要处理的评论。

代码环节不同：任务在 `code/<task-id>` 分支上工作，审查评论写在 Git 合并请求的评审线程上
（`git_merge_request` 工具的 `threads` / `comment`），门禁统计的是本轮新增的 open 线程
（`crates/agent-runtime/src/code_quality.rs` 的 `ThreadSnapshotNode` + `CodeQualityGateNode`），
不是 Arche 评论。在 `code` 环节用 `arche comment list` 读不到本轮评审意见。

不需要在评论上加质量标签，也不需要按 target 反推环节。

约束：

- 审查评论只能写在本环节的任务分支上（代码环节写在任务 MR 的评审线程上）；
- 不能在 `main` 主分支上留下审查评论；
- 合入、清理和评论同步沿用现有分支规则；
- 架构设计和详细设计即使共享 `technical` 空间，也因为在不同任务分支上工作而互不可见。


## 9. 各环节门槛

### 9.1 需求设计

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 至少一个完整用户任务：`User -> System -> Module -> Function -> Story` 链路成立；所有已创建需求对象符合 Arche 定义，`arche check requirement` 无错误 |
| L3 主路径覆盖 | 每个主用户的核心任务都有故事和功能覆盖；主路径从起点到结果完整；每个基本功能有模块归属、类型和类型所需字段 |
| L4 完备性 | 反复检查每个对象是否遗漏关联对象：User 的需求/处境/故事；Story 的主角/支持者/前置条件/功能/异常/结果；Function 的输入/输出/效果/错误/调用者；System/Module 的功能归属、用户和边界。补充次要用户、低频场景、权限、并发、非功能需求，直到没有新增对象 |
| L5 文风 | 语言准确、术语统一；命名一致；没有无法判定的表述；没有重复、矛盾和歧义 |

### 9.2 交互设计

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 至少一个 RequirementFunction 有一条完整交互路径：`InteractionSystem -> entry -> 顶层对象 -> 必要元素 -> InteractionFlow`；Flow 写清触发、步骤、结果和失败；至少一个非容器操作元素；`arche check interaction` 无错误 |
| L3 主路径覆盖 | 每个基本用户可见功能都有 Flow；主路径引用实际页面、容器和操作元素；top_level 和 entry 完整；基本元素具备类型要求字段 |
| L4 完备性 | 反复检查每个对象：Element 的宿主、children、状态、notes；Flow 的功能、元素、异常、失败、取消、回退、空/加载/禁用状态；Function 是否有 Flow；menu/notification/tooltip 的宿主或 anchor；CLI 的子命令、参数、mode 根命令。直到没有新增路径或状态 |
| L5 文风 | position、notes、Flow description 准确、简洁、无歧义；操作名称和术语统一；不写实现细节；没有装饰性、不可达或重复元素 |

### 9.3 视觉设计

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 至少一个页面及其直接 视觉元素有默认状态效果图；每张图结构合法：topic 标题非空，topic.body 恰好一张 `DocumentImage`，图片为 image/png 且数据非空 |
| L3 主路径覆盖 | 基本功能涉及的所有页面和 视觉元素都有默认状态效果图；每个元素图片只表达该元素，页面图片表达完整页面 |
| L4 完备性 | 反复检查每个元素和状态：默认、禁用、加载、错误、空、选中、悬停、校验失败；每个页面、dialog、menu、notification、tooltip 是否有图；每张图是否有正确归属。直到没有缺失或多余图片 |
| L5 文风 | 图片中的文案、标签、状态名称与交互设计一致；布局、层级、间距、字体、颜色和状态表达统一；不同状态可明确区分；没有错字、歧义、缺图或重复图 |

CLI 的 command、mode 不参与 视觉设计等级。

### 9.4 架构设计

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 至少一个核心流程有完整架构路径：系统、模块、层的边界，关键接口和依赖方向；技术设计对象符合 Arche 定义，`arche structure check` 通过 |
| L3 主路径覆盖 | 每个基本功能所需的模块、层和关键接口都有定义；职责和依赖方向明确；主流程可以沿模块和接口完整追踪 |
| L4 完备性 | 反复检查每个架构对象：Module/Layer 的职责、对外接口、依赖、数据所有权；Interface 的生产者、消费者、契约；核心流程的模块和接口；错误、状态、并发、安全、可观测性等横切关注点；外部依赖、非功能约束、关键设计决定。直到没有新增组件或接口 |
| L5 文风 | 职责边界、接口契约、依赖方向表述精确；术语统一；没有模糊词；关键设计决定写清理由；能直接指导详细设计 |

### 9.5 详细设计

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 至少一个核心模块有完整详细设计：类、接口、函数、参数、数据结构和状态变化；对象符合 Arche 定义 |
| L3 主路径覆盖 | 每个基本功能所需的类、接口、函数、数据结构和状态转换都有定义；主路径的输入、处理、输出完整；可以直接开始实现主路径 |
| L4 完备性 | 反复检查每个设计对象：Class/Struct 的字段、不变量、生命周期；Function 的参数、返回、错误、边界；Interface 的实现者、调用者、契约；状态机的所有状态和转换；持久化、并发、外部 I/O、校验、事务、幂等、配置、可观测性。直到没有新增类、函数或状态 |
| L5 文风 | 类型、不变量、状态机、数据格式、错误语义精确；命名一致；没有歧义；能直接指导代码实现 |

### 9.6 代码

| 等级 | 新增标准 |
|---|---|
| L2 基础可用性 | 项目能构建、能启动；至少一个完整用户可见路径能在开发或测试环境跑通；没有编译错误、缺失依赖或启动即崩溃 |
| L3 主路径覆盖 | 基本功能全部实现；主用户旅程可以端到端完成；主路径没有占位实现、硬编码假数据、未接通接口或明显 TODO；关键路径有基本测试或可复现运行证据 |
| L4 完备性与实现质量 | 承诺范围内的全部功能都已实现；每个详细设计单元有对应代码或有明确理由；错误、空、加载、超时、重试、取消、权限、并发、持久化、迁移、配置、日志和可观测性等非基本路径大部分补齐；性能和安全的基础要求满足；关键异常路径有测试或证据；每个函数的实现最简、内聚、边界清晰、错误可控、资源可控、可测试、与详细设计一致 |
| L5 风格 | 代码风格、命名风格、注释风格达到项目要求 |

#### L4 每个函数的检查项

```text
1. 最简必要复杂度：无多余抽象、分支、依赖、死代码和未使用参数
2. 单一职责与逻辑内聚：同一抽象层级，不混合 I/O、业务、格式化和持久化
3. 边界与契约：参数、返回、错误明确，外部输入在边界校验
4. 控制流：早返回、低嵌套、条件可读
5. 错误处理：不吞错、不空 catch、不对外部输入 unwrap、失败时清理资源
6. 资源与副作用：文件、连接、锁、事务明确释放，副作用显式隔离
7. 数据与所有权：所有权、借用、生命周期清晰，可变状态范围最小
8. 可测试性：依赖可注入，时间、随机、I/O 可替换
9. 复用与抽象：重复逻辑合理提取，不为复用制造错误抽象
10. 并发与异步：异步不阻塞，锁范围小，超时、取消、重试安全
11. 安全边界：输入校验、权限、注入、路径和秘密管理
12. 性能：无明显 O(n²)、循环内 I/O、重复查询
13. 可观测性：关键失败有日志和错误上下文，不打印敏感信息
14. 与详细设计一致：类型、状态机、错误语义、数据格式一致
```

#### L5 风格标准

代码风格：

- formatter 和 linter 通过；
- 结构与项目现有代码一致；
- 函数职责单一，控制流清晰；
- 重复代码少，没有明显死代码和过度抽象。

命名风格：

- 类、函数、变量、文件、模块命名一致；
- 使用领域术语，不用含糊缩写；
- 名称能表达用途，不误导。

注释风格：

- 注释解释“为什么”，不重复“代码做了什么”；
- 公开接口有必要的契约说明；
- 没有过期、错误或误导性注释；
- TODO 说明原因和后续处理；
- 注释语言和风格与项目一致。

### 9.7 产品

产品不运行 reviewer，运行四个顺序测试：

```text
test_l2 -> test_l3 -> test_l4 -> test_l5
```

| 测试 | 内容 |
|---|---|
| L2 | 软件可安装/启动，能完成一个主任务 |
| L3 | 基本功能端到端可用 |
| L4 | 全部承诺功能、错误/边界/回归场景可用 |
| L5 | 性能、体验、可访问性、稳定性达到要求，几乎无缺陷 |

等级判定：

```text
test_l2 有 bug -> L1
test_l2 通过，test_l3 有 bug -> L2
test_l2、test_l3 通过，test_l4 有 bug -> L3
test_l2、test_l3、test_l4 通过，test_l5 有 bug -> L4
四个测试全部通过 -> L5
```

- 测试按顺序运行；
- 后面的测试可以继续运行以收集 bug，但不能把等级提高到失败点之上；
- 产品等级是实际测试评价，可以下降；
- 测试发现的 bug 进入代码或测试池；
- 产品没有下一个环节，不创建下游交接 Issue。

## 10. 智能体

每个环节使用独立的工作流、独立的设计智能体和独立的 4 个 reviewer。不共用工作流，不使用 `design_scope` 之类的环节参数，不把不同环节塞进同一个智能体。

| 质量环节 | 工作流 | 工作智能体 |
|---|---|---|
| requirement | `requirement_design` | `requirement_design:designer` |
| interaction | `interaction_design` | `interaction_design:designer` |
| visual | `visual_design` | `visual_design:designer` |
| architecture | `architecture_design` | `architecture_design:designer` |
| detail | `detailed_design` | `detailed_design:designer` |
| code | `code_develop` | `code_develop:developer` |
| product | `integration_test` | `integration_test:test_l2` ... `test_l5` |

代码环节的工作阶段名是 `develop`，不是 `design`；工作智能体类型为 `CodeDevelopAgent`。代码环节先执行 `test`，测试通过后才进入 L2-L5 reviewer，避免用高成本的 reviewer 检查明显无法构建或测试失败的代码。

架构设计和详细设计不再复用 `design` 工作流。`design` 工作流只保留给历史设计变更，不参与质量分级。

### 10.1 工作智能体

```text
requirement_design:designer
interaction_design:designer
visual_design:designer
architecture_design:designer
detailed_design:designer
code_develop:developer
```

工作智能体通过 `project` 工具读取当前项目质量：

```json
{"action": "quality_get"}
```

工作智能体、reviewer 决策节点和平台使用同一公式：

```text
blocking_reviewers = min(4, 当前项目等级 + 1)
```

不读取下一环节等级，不接收目标等级，任务 input 不保存质量等级。

工作提示词说明：

```text
用 project quality_get 读取项目当前等级。
本轮只有前 min(4, 当前等级 + 1) 个 reviewer 的评论会打回。
后面的 reviewer 会审查和评论，但不阻塞。
读取审查评论时只读取当前任务分支的 open 评论。
```

### 10.2 Reviewer

每个环节四个 reviewer：

```text
requirement_design:l2_reviewer     ... l5_reviewer
interaction_design:l2_reviewer    ... l5_reviewer
visual_design:l2_reviewer             ... l5_reviewer
architecture_design:l2_reviewer   ... l5_reviewer
detailed_design:l2_reviewer       ... l5_reviewer
code_develop:l2_reviewer           ... l5_reviewer
```

每个 reviewer 的提示词、检查项和证据命令按环节硬编码，不通过 `quality_stage` 参数在运行时选择不同标准。

Reviewer 规则：

- 只检查自己等级的增量标准；
- 假设更低等级已通过；
- 只写自己等级的评论；
- 不判断是否阻断；
- 不因为更高等级的问题写评论；
- 评论写在本环节的任务分支上（代码环节写在任务 MR 的评审线程上）；
- 读取评论时只读取当前分支的 open 评论；
- 评论写入对应的设计空间或代码审查对象。

### 10.3 产品测试智能体

```text
integration_test:test_l2
integration_test:test_l3
integration_test:test_l4
integration_test:test_l5
```

每个测试只输出通过/失败和 bug 列表，不写审查评论。

### 10.4 实现原则：代码优先

每个环节独立实现，不改造旧工作流，不共用工作流或提示词。确定性 helper 可以共享，但工作流、角色、提示词和审查标准按环节硬编码。

能用代码完成的逻辑全部用代码：

- 准备分支、检出、清理；
- 枚举待审查对象、元素、文件、函数和差异；
- 运行 `arche check`、`arche structure check`、构建、测试和 linter；
- 收集 open 评论，统计评论数量；
- 计算阻断预算和连续无评论前缀；
- 上传、提交、推送；
- 创建下游交接 Issue 和评论处理 Issue；
- 生成合并请求；
- 产品四测试的执行和等级判定；
- 质量等级读写。

只有需要判断、创作或审查的内容才交给 LLM：

- 写需求、交互设计、视觉效果图、架构设计、详细设计、代码；
- 判断本级标准是否满足并写审查评论；
- 生成提交消息；
- 产品测试发现 bug 后的归因说明。

LLM 不应负责：统计评论、判断阻断预算、计算等级、创建 Issue、创建 MR、上传或检查文件是否齐全。这些都由确定性代码完成。

## 11. 质量档案

```text
project_quality
  project_id
  requirement
  interaction
  visual
  architecture
  detail
  code
  product
  updated_at
```

取值 `0..4`：

```text
0 = L1
1 = L2
2 = L3
3 = L4
4 = L5
```

历史：

```text
project_quality_history
  project_id
  stage
  old_level
  new_level
  source
  task_id
  evidence
  created_at
```

- 前六个环节由任务候选等级在合入后提升；
- 产品由测试结果直接写入；
- 日常检查不写质量等级。

## 12. 质量工具的入口

不新增独立的 `quality` 工具。质量读写是 `project` 工具的子命令：

```json
{"action": "quality_get"}
```

返回当前项目的七项质量等级。

```json
{"action": "quality_get", "include_changes": true}
```

同时返回等级变更记录。

```json
{
  "action": "quality_set",
  "stage": "requirement",
  "level": 3,
  "source": "review_l3",
  "evidence": "reviewer 1..3 无评论，变更已合入"
}
```

- `quality_get` 只读；
- `quality_set` 只用于平台确定性的等级更新，不直接暴露给普通工作智能体；
- 前六个环节使用只升不降的写入；
- 产品测试使用精确写入，允许下降。

## 13. 日常检查

日常检查不再参与等级计算。

保留日常检查用于：

- 发现问题；
- 向对应环节的池子创建 Issue；
- 审计质量档案与产物是否一致。

日常检查不得直接修改 `project_quality`。如果发现等级和实际不符，创建 Issue，由下一轮工作或产品测试修正。

## 14. 与旧机制的区别

旧机制：

```text
读取下一环节等级 -> 计算目标等级 -> 只运行前 N 个 reviewer
```

新机制：

```text
读取本环节当前等级 -> 固定阻断预算 -> 四个 reviewer 全部运行
-> 连续无评论前缀提升等级
-> 向下游交 Issue
```

因此：

- 不再读取下一环节等级；
- 不再有 `target_quality_level`；
- 不再跳过 reviewer；
- 不再由日常检查写等级；
- 等级提升只发生在 reviewer 前缀通过并合入后；
- 产品由四个顺序测试直接评价。

## 15. 已知取舍

1. **等级单调上升。** 前六个环节的 reviewer 机制只升不降，回归通过 Issue 和产品测试处理。产品等级可以下降。
2. **阻断预算固定。** 任务开始时的等级决定本次哪些 reviewer 能打回；审查过程中等级提升不改变本次预算。
3. **等级在合入后生效。** 未合入的候选等级不进入项目档案。
4. **第一版按项目记等级。** 如果新功能被老功能的高等级拖累，再引入按功能或模块记等级。
