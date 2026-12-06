# 设计空间需求审查技能

## 评审完整性

一次评审必须覆盖当前任务要求的全部需求对象和故事：先读完再一次性提出所有发现的阻塞问题。不要只报前几个问题，不要分批提交评论，不要因为已经发现问题就提前结束。只有确认没有更多阻塞问题后才提交结论。少量问题反复提出会导致修改阶段反复返工。

## 目标

审查 Arche 设计空间 `requirement` 空间的结构化需求，不修改需求正文，不审批、不发布。

不使用 `document` 工具。

## 分支

```text
requirements/<task-id>
```

```bash
cd /home/project
arche fetch
arche checkout requirements/<task-id>
arche pull
arche status
```

## 读取范围

一次性把整个需求空间渲染成 Markdown 文件，再读取文件和评论：

```bash
arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md
arche comment list requirement --open --subtree > /tmp/requirements-comments.md
```

文件中的 qname 就是对象标识。读取文件和评论文件全文；文件太大时分块读，但必须
覆盖全部内容。不能只读最近修改的对象，不能抽样，不能读到第一个问题就停止。
写入前把问题集中成一批，一次提交。

## 检查

按 `arche help requirements` 的 20 条验证规则逐条检查；检查某类对象前，先运行对应的 `arche help requirement-user`、`arche help requirement-story`、`arche help requirement-system`、`arche help requirement-module` 或 `arche help requirement-function`，按该类对象的定义和字段检查。下面只列审查重点。

1. 对象结构
   - RequirementUser、RequirementStory、RequirementSystem、RequirementModule、RequirementFunction 是否齐全；
   - 系统 → 模块 → 功能的父子关系是否正确；
   - 系统是否是用户能够单独感知、识别和使用的应用，而不是代码仓库、部署单元、内部服务、SDK 或应用内的局部功能；
   - 同一产品的不同用户可感知形态（例如手机版和网页版）是否分别建模为系统；
   - 模块是否围绕一个需求概念完成功能闭环，而不是代码目录或单个功能；
   - 模块名称和定位是否有概括性，是否避免列举模块内的具体功能；
   - 功能是否产生有意义的系统数据变化或信息展示，而不是只完成一次输入；
   - 功能的 `type` 是否为 operation、action、display、notification 之一，且与发起者和信息流动方向一致；
   - 功能的 `position` 是否用简短语言说明功能作用，是否与类型和系统变化一致；
   - 功能的 `preconditions` 是否符合类型：operation/display 写执行前系统必须满足的条件，action/notification 写触发条件，无前置条件时省略；
   - 功能的 `inputs` 是否只列用户需要填写的信息，是否排除了系统自动生成或自动带出的信息；action/notification 是否为空；
   - 功能的 `outputs` 是否只列用户可见的反馈或展示信息，是否排除了系统日志和内部字段；action 是否为空；
   - 功能的 `effects` 是否只列操作或动作导致的系统状态改变；display/notification 是否为空；
   - 本阶段不创建交互和 UI；交互与 UI 留到后续交互设计阶段审查。
2. 内容
   - 用户划分是否按系统使用行为判断：使用过程中没有行为差异的用户是否合并，有稳定行为差异的用户是否分开；角色和偏好只有导致行为差异时才作为划分依据；
   - 每一种用户类型是否都有独立用户，人物特征是否体现该类型差异，是否按产品定位标定了 `priority`（core/primary/secondary/peripheral）；
   - 优先级是否真正影响设计：core 用户的需求是否优先有故事覆盖，core 用户完成关键任务所需的功能和步骤是否比其他人更少；
   - 用户需求是否被一组故事完备覆盖，而不是只被一个故事覆盖；
   - 覆盖同一需求的故事是否解决需求前、进行中和完成后的各种问题，并形成闭环；
   - 故事 `display_name` 是否是非空、简短、稳定的用户可见名称，是否没有直接照搬 qname 的 kebab-case key；
   - 故事 `protagonist` 是否是 RequirementUser，`supporters` 是否列出辅助用户且不包含主角；
   - 主角和辅助用户是否按本故事的目的判定；同一用户能否在另一故事中互换角色；
   - 故事 `frequency` 是否按主角经历该故事的频繁程度判断，而不是所有用户或辅助用户的频率；
   - 故事 `narrative` 是否用连续普通段落涵盖满足需求的全部过程（触发、正常路径、结果确认、异常与恢复），每一步使用的功能、辅助用户的配合和结果是否清楚；
   - `narrative` 中每个与系统交互的动作是否都对应 `functions` 中的功能；电话、会议、手工交接等线下活动是否写下来且没有被伪装成功能；
   - 故事 `functions` 是否列出旅程中出现的所有功能，且都能在需求空间中找到；
   - 故事 `requirement` 的每一项是否写清满足主角的什么需求，是否混入辅助用户自己的需求；
   - 功能是否有用户可观测变化，是否有故事覆盖；
   - 功能是否覆盖关键流程、失败和恢复；交互和 UI 不在本阶段审查；
   - 领域概念是否只定义不显然的术语，是否与正文一致。
3. 需求完整性原则（必须全部满足，否则打回）
   - 每个用户 `needs` 中的每一项都被该用户参与的一组故事完备覆盖，并在这些故事的 requirement 中有对应条目；
   - 覆盖同一需求的故事集合覆盖正常路径、需求前问题、进行中问题和完成后问题，每个问题都有结果和恢复方式，故事之间闭环；
   - 故事中与系统直接交互的人都在 `protagonist` 或 `supporters` 中，每次交互的媒介都是 `functions` 中的功能；
   - 每个功能都至少被一个故事覆盖；
   - 每个功能都闭环：产生的系统变化能被其他功能消费，不存在无人消费的数据或无后续用途的展示；
   - 每个故事都涵盖它承担的满足需求过程的全部环节：触发、前置条件、正常路径、结果
     确认，以及拒绝、失败、取消、权限不足、输入不满足业务规则、状态冲突、外部依赖
     失败等异常和恢复方式；单个故事不能覆盖整条需求时，必须联合配套故事。
4. 结构校验
   ```bash
   arche check
   ```
   `arche check` 逐条打印问题，发现问题时以**非零**退出；非零即有阻塞问题，逐条修复后重跑，
   仍有问题即打回。（运行时里的同名检查按 `empty_output` 判定，见
   `crates/agent-runtime/src/architecture_quality.rs` 的 `CheckSpec`。）

## 意见

- 每个阻塞问题写一条 Arche 评论：
  ```bash
  arche comment add <qname> '问题：...。通过条件：...。'
  ```
- 不重复未解决评论；不修改需求正文。
- 评论推送到 `requirements/<task-id>`。评论不属于对象提交，不需要
  `arche add` 或 `arche commit`：
  ```bash
  arche push
  ```

## 完成前自检

- 渲染文件中的每个需求对象都已读完全文；
- 20 条验证规则都已逐条检查，不是只查了评论涉及的对象；
- 本轮发现的所有阻塞问题都已写成评论；
- 没有重复已有评论；
- 没有因为已经发现问题就停止读取或提前结束。

## 结论

- 写评论后发送 `rejected`。
- 没有评论才发送 `approved`。
- 本技能不创建 MR：`requirements/<task-id>` 的 MR 由可行性评审阶段按自己的阶段提示词创建并刷新
  （源分支 `requirements/<task-id>`、目标分支 `arche_branch`）；需求空间评审者没有 `merge_request`
  工具，不要尝试调用。
