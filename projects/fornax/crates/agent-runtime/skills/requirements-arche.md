# 设计空间需求分析技能

## 目标

在 Arche 设计空间的 `requirement` 空间，把项目说明书、澄清 Issue 和现有源码转成结构化需求对象。

需求不再写锚点文档。不要使用 `document` 工具。

## 结构映射

- 领域模型 → `concept/requirement/...` 概念对象
- 用户 → `RequirementUser`：产品设计研究用的假想角色（persona），不是真实人物，禁止使用真实人物信息
- 需求故事 → `RequirementStory`
- 系统 → `RequirementSystem`：用户能够单独感知、识别和使用的一个应用；同一产品的手机版和网页版是不同系统；边界按用户理解划分，不按技术实现
- 模块 → `RequirementModule`：围绕一个需求概念的一组功能，完成该概念的功能闭环，例如“订单管理”；名称和定位要有概括性，不列举模块内的具体功能
- 功能 → `RequirementFunction`：系统能力的最基本单位；每次执行形成一次完整的用户与系统之间的信息流动，按发起者和流向分为操作（用户→系统）、动作（系统→系统）、展示（用户←系统）、通知（用户←系统）。判断依据：独立产生信息流动（用户可感知的状态改变或信息展示），且不可再拆

用户划分两原则：

1. 产品中角色不同的人是不同用户，例如普通用户和管理员、仓库管理员和快递员。
2. 同一角色下，因偏好或状况不同而产生对产品有意义的差异化行为的人，也是不同用户。例如学生客户更愿意比价和找优惠券，公司职员更愿意尽快完成交易。

对每一种用户类型设计一个用户，按类型特征设计人物，并根据产品定位为每个用户标定 `priority`：`core`（核心用户）、`primary`（主要用户）、`secondary`（次要用户）、`peripheral`（边缘用户）。优先级用于指导故事和功能设计：核心用户的需求优先满足，故事优先形成完整闭环，关键任务的步骤和功能最少。

## 设计方法

需求设计分为项目启动阶段和交叉验证阶段，完整方法以 `arche help requirements` 为准；每次进入 work 阶段先运行该命令读取全文。读取 help 时不要用 `head`、`tail`、`sed` 截断，必须完整读取。

编辑或检查某类对象前，先运行对应的帮助并遵守：`arche help requirement-user`、`arche help requirement-story`、`arche help requirement-system`、`arche help requirement-module`、`arche help requirement-function`。不要凭记忆写字段。

启动阶段从项目文档、澄清议题和代码推测项目定位；据此识别用户，先按用户在系统中的角色分类型，再按背景和偏好分子类型，分类成立的标准是使用系统时确有行为差异；每类设计一个代表。再综合用户特征和三种来源确定系统与形态，并把用户加入对应系统。

交叉验证阶段按 20 条规则循环：用户需求、需求故事覆盖、故事校验、功能概念与模块归属、模块闭环、用户与系统一致性、故事用户、故事集合完整性、功能有效性、功能故事覆盖、概念一致性、模块正确性、跨模块闭环、优先级与频率、系统级一致性、现有实现核对、孤儿、重复、断点、越界与术语。每轮发现新增、删除或改挂接后，从受影响规则重新开始；全部通过且一轮无变化才结束。

需求设计不创建交互和 UI。

## 被打回后

收到评审意见后不能只机械按评论逐条修补。先判断每条评论的根因：它是单个对象的问题，还是某个整体设计错误（用户划分、需求拆分、故事覆盖、功能边界、概念或模块划分）的表现；如果是整体错误，先修复整体设计，再同步修正所有受影响对象，而不是只改评论所在位置。

先把整个需求空间渲染成 Markdown 文件并读取全文：

```bash
arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md
arche comment list requirement --open --subtree > /tmp/requirements-comments.md
```

再按 `arche help requirements` 的 20 条验证规则，对 `requirements/<task-id>` 的整个需求空间做一次完整检查；把所有不符合项连同评论问题一起修复，包括与评论不相关的问题。在 `task_comment` 中说明根因、整体修复范围和评论之外的额外修复项。修复后重新从规则 1 检查到规则 20，直到没有新的不符合项。

非功能需求当前没有独立对象；能落到系统、模块或功能字段的就写入，不能落下的不要伪造对象。

## 分支与提交

当前任务分支固定为：

```text
requirements/<task-id>
```

准备：

```bash
cd /home/project
arche fetch
arche checkout <arche_branch>
arche pull
arche checkout requirements/<task-id> || arche checkout -b requirements/<task-id>
arche status
```

修改只在 `requirements/<task-id>` 分支进行，不直接写 `main`。

提交（结构检查是提交门禁，必须按退出码判断：`arche check` 发现问题时逐条打印并以非零退出，非零即先修好再提交）：

```bash
arche check || { echo '结构检查未通过：修好后再提交' >&2; exit 1; }
arche add -A
arche commit -m "Requirements for issue <issue-id>"
arche push
```

## 创建对象

```bash
arche create requirement-user --name "<角色 id>" --display-name "<假想角色姓名>"
arche create requirement-story --name "<故事 key>" --display-name "<故事名称>"
arche create requirement-system --name "<子系统名称>" --display-name "<系统名称>"
arche create requirement-module --name "<模块/功能集名称>" --parent <system-qname> --display-name "<模块名称>"
arche create requirement-function --name "<功能 key>" --parent <module-qname> --display-name "<功能名称>" --type <operation|action|display|notification> --position "<功能定位>" \
  --precondition "<前置条件>" --input "<输入信息>" --output "<输出信息>" --effect "<系统状态改变>"
```

修改已有对象统一用 `arche update <qname>`，字段参数与 `arche create` 相同；
标量字段和引用字段都使用专用参数，例如 `--display-name`、`--priority`、
`--user`、`--protagonist`、`--supporter`、`--function`、`--story`。创建和
更新都可以用 `--json 文件|JSON` 一次传入全部字段，JSON 优先于普通参数；批量创建
用 `arche batch --json 文件.json`。

领域概念：

```bash
arche concept mkdir concept/requirement/<dir>
arche concept create concept/requirement/<dir>/<key> \
  --name "<展示名>" --explanation "<定义>"
```

## 写字段

```bash
arche update <qname> --position "一句话定位"
arche update <qname> --need "需求项"
arche update <qname> --precondition "前置条件"
arche update <qname> --input "用户需要填写的信息"
arche update <qname> --output "用户看到的信息或反馈"
arche update <qname> --effect "系统状态改变"
arche update <qname> --json fields.json   # narrative、requirement 等复杂字段
arche update <qname> --protagonist <user-qname>
arche update <qname> --supporter <user-qname> --supporter <user-qname>
arche update <qname> --function <function-qname> --function <function-qname>
```

字段按对象类型使用：

- User：字段、`display_name`、`situations`、`needs` 的完整写作规则以
  `arche help requirement-user` 为准；写用户前先执行该命令并遵守。
- Story：`display_name`, `protagonist`, `supporters`, `preconditions`, `frequency`, `narrative`, `functions`, `requirement`
- System：`display_name`, `position`, `app_form`, `users`, `modules`
- Module：`display_name`, `position`, `functions`
- Function：`display_name`, `type`, `position`, `preconditions`, `inputs`, `outputs`, `effects`
- Interaction：`description`, `ui`

## 需求故事

故事格式版本为 3：

- `display_name`：故事的用户可见名称，用简短中文概括这段旅程；`name` 只是 qname 的 ASCII kebab-case key，两者不要互换；
- `protagonist`：主角，必须是一个 RequirementUser qname；故事要满足的是主角的需求；
- `supporters`：辅助用户 qname 列表，包含配合者、被通知者等，但不包含主角；他们只帮助主角满足需求；
- `frequency`：主角经历本故事的频繁程度，不是所有用户或辅助用户的平均频率；使用 `always`、`often`、`sometimes`、`rarely`；
- 主角和辅助用户按故事判定：同一用户可以在“发送快递”中是主角，在“管理仓库货物”中是辅助用户；
- `narrative`：故事的详细情节，用连续普通段落写完整用户旅程——主角如何用一系列功能满足需求，辅助用户如何配合，每一步发生什么；不要拆成 topic；每个与系统交互的动作都必须对应 `functions` 中的功能；电话、会议、手工交接等线下活动也要写，但不列功能；
- `functions`：旅程中出现过的所有功能 qname 列表；
- `requirement`：字符串列表，每一项写清满足主角的什么需求。

`arche show <qname>` 检查字段，`arche check` 验证引用和文档字段。

需求完整性原则（必须保证）：

1. 每个用户需求都必须被一组故事完备覆盖，而不是只被一个故事覆盖。覆盖同一需求的故事要共同解决满足需求过程中的问题，并形成闭环：正常路径、需求前问题（信息不足、资格/权限不足、前置条件不满足）、进行中问题（缺货、失败、取消、状态冲突、外部依赖失败、业务规则不满足）、完成后问题（不满意、退货、退款、投诉、售后、撤销、再次使用）。每个问题都要有结果和恢复方式。
   例：“购物”需求不能只由“购买商品”故事满足；还需要“浏览商品/与卖家沟通”（信息不足）、“预购/缺货登记”（缺货）、“退货/退款”（不满意）等故事联合覆盖。
2. 故事中与系统直接交互的人必须是用户，并且是 `protagonist` 或 `supporters` 中的用户；交互媒介必须是功能并出现在 `functions`。
3. 每个功能都必须至少被一个故事覆盖。
4. 功能必须闭环：产生的系统变化必须能被其他功能消费，不能是无人消费的数据或无后续用途的展示。
5. 每个故事必须涵盖它承担的满足需求过程的全部环节：触发、前置条件、正常路径、结果确认，以及拒绝、失败、取消、权限不足、输入不满足业务规则、状态冲突、外部依赖失败等异常和恢复方式；不能只写一个功能或一个阶段。单个故事无法覆盖需求全过程时，必须补配套故事。

## 依据

- 只写项目说明书、Issue、现有需求和源码能确认的事实。
- 子系统按用户可感知的软件划分；模块围绕一个需求概念、完成该概念的闭环；功能必须产生用户可观测变化。
- 每个故事至少关联一个用户和一个功能；`protagonist` 不能出现在 `supporters` 中；没有归属功能的故事不创建。
- 不写代码实现、技术方案和数据库设计。

## 提交评审

写完后调用 `task_allowed_operations`，再调用 `task_operation`，使用返回的 `completed` 操作名提交文风审查。
