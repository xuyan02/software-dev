# RFC 0020：需求子系统

- 状态：已接受；已修订为项目文档与需求文档两个独立聚合
- 日期：2026-11-09（2026-11-11 修订）
- 关联：[ADR 0004 Issue 是问题空间，Requirement 是承诺空间](../adr/0004-issue-vs-requirement.md)、[RFC 0008 软件生命周期模型](0008-software-lifecycle-model.md)、[RFC 0009 产物血缘、基线与变更管理](0009-artifact-lineage-baselines-and-change.md)、[RFC 0010 辅助系统注册与产物契约](0010-auxiliary-systems-and-evidence.md)、[RFC 0011 需求管理与需求分析](0011-requirements-management.md)、[RFC 0012 架构与设计管理](0012-architecture-and-design-management.md)
- 取代：本 RFC 取代 RFC 0011 中以 Requirement 聚合为中心的需求管理模型、“需求文档为自由文本”的假设，以及 RFC 0017 中独立的 ProjectBrief 聚合。

> 2026-11-11 修订：项目层不再并入需求文档。项目文档（定位、背景、目标、非目标、分期计划、约束、风险、术语表）与需求文档（当前结构以《需求文档写作说明书》为准）是两个独立聚合，各自有草案、版本和审批。本文下面描述“合并为一份文档”的章节保留为设计历史；实现与 API 以 `docs/api/README.md` 的「需求与技术设计」小节和 `docs/design/project-document-writing-guide.md` 为准（迁移 `0034`、`0035` 建的表已被 `0067_drop_anchor_documents.sql` 删除，见下「实现状态」与 §13）。

## 实现状态（2026-12 更新）

**当前实现已从「数据库文档聚合」迁移到「Arche requirement 空间对象」。** 本节的旧清单描述的是迁移
前的实现，其中存储、HTTP API、MCP 工具与 Web 页面都已不存在：

- `requirements_documents*`、`project_documents*`、`requirements_approvals` 等表在
  `migrations/0067_drop_anchor_documents.sql` 中 drop；
- `crates/api-http/src/lib.rs` 的路由里没有 `requirements-document` 端点；
- MCP 没有通用 `document` 工具，也没有 `get_requirements_document` / `apply_requirements_operations`
  之类的工具；
- 控制台没有项目文档页/需求文档页，需求内容在 `/projects/{id}/arche` 对应的设计空间里编辑与评审。

当前链路：需求分析师在 Arche `requirement` 空间写对象 → 设计空间合并请求 → 人类审批/快进合入。
下面列出的 §10 数据模型 DDL、§11.1 REST 端点表、§11.2 MCP 工具清单、§11.4 Web 页面清单都是迁移前的
设计记录，实现时不要照抄。

### 历史实现（2026-11-11）

已实现：

- 领域模型：项目文档（positioning、background：context / problems、goals / non_goals / constraints / risks / glossary）和需求文档（users / functions / operations / stories / interactions / screens / images）。
- 应用服务与端口：读取文档、草案、应用操作、校验、审批、版本查询、审批历史，两个文档各自独立。
- 存储：Postgres（迁移 `0010_requirements_documents.sql`、`0029_requirements_approvals.sql`、`0034_project_documents.sql`、`0035_remove_requirements_project_layer.sql`）和内存适配器；版本不可变、草案 revision、操作日志、审批记录、幂等、冲突。
- 审批：每个草案 revision 必须审批；批准和发布在同一事务中完成，拒绝只记录审批记录。项目文档先审批，需求文档再审批。
- HTTP API：GET 文档/草案/版本/审批历史，POST 操作/校验/审批（`If-Match` 传递 revision）。
- MCP 工具：项目文档使用通用 `document` 工具，通过 `action` 选择 `toc`、`draft_open`、`draft_create`、`content`、`add`、`update_text`、`update_title`、`delete`、`move`、`validate`、`annotations_list`、`annotate`、`resolve_annotation`、`approvals`、`versions`、`decide`（`kind = project`）；需求文档 `get_requirements_document`、`get_requirements_draft`、`apply_requirements_operations`、`validate_requirements_document`、`decide_requirements_draft`、`list_requirements_approvals`。
- Web：项目文档页和需求文档页分别渲染，支持批准、打回和审批历史。
- 测试：领域单元测试、HTTP 端到端测试、Postgres 集成测试（无 `TEST_DATABASE_URL` 时跳过）。

尚未实现：

- 图片二进制上传与对象存储；当前只有图片元数据和引用模型。
- 交互设计/UI 设计的独立阶段评审门禁和阶段版本；当前操作已支持这些内容，但阶段审批未强制。
- CLI 命令。
- Postgres 集成测试尚未在本地数据库上运行。

## 0. 结论（2026-11-11 修订版）

系统维护**两个独立聚合**：项目文档（为什么做、边界、成功标准）与需求文档（为谁做、做什么、怎样算做到）。
需求以 Arche `requirement` 空间的对象承载，设计变更走设计空间合并请求，不再有
`requirements_documents` / `project_documents` / `requirements_approvals` 这类表（0067 已删除）。
两份 2026-11-09 清单都按「一个项目一份需求文档、项目层 + 需求层两层」写，与这里相反，已移入[附录：设计历史](0020-requirements-subsystem-history.md)，只用于记录修订过程。

## 1. 目标与非目标

### 1.1 目标

- 让项目只有一份结构化、可版本化、可并发的需求真相。
- 让 Agent 通过结构化操作高效、安全地做需求分析，而不是编辑长文本。
- 让人类能阅读、评审、批准一份清晰的需求文档。
- 让用户模型、功能、故事、操作之间有明确关系和粒度。
- 让需求分析从“写文档”变成“可校验的结构化建模”。
- 让交互设计和 UI 设计与需求共用同一份结构化文档，而不是另起文档或第二真相。
- 让 UI 设计可以引用、版本化和评审图片资产，同时保持结构化规格为真相。
- 让多个 Agent 可以同时工作，冲突显式可见、可处理。
- 让需求文档与 Issue、设计、任务、测试、发布形成追溯。
- 让需求分析阶段有明确的评审和基线。

### 1.2 非目标

- 不实现跨项目需求、需求共享或需求市场。
- 不实现 Opportunity、产品线或组合层级。
- 不把需求文档做成自由文本 Wiki；文本编辑不是真相。
- 不实现像素级设计工具；交互和 UI 以结构化规格、界面结构和外部设计引用进入需求文档，不把 Foundry 做成 Figma。
- 不实现图片像素编辑；图片在外部工具制作或生成，Foundry 管引用、版本、标注、评审和访问控制。
- 不实现实时协同编辑/CRDT；先做乐观并发和显式冲突。
- 不实现自动批准；批准由人或授权角色完成。
- 不实现通用流程建模；故事和操作不是 BPMN。
- 不要求所有需求一开始就完整；草案允许不完整，发布前必须通过校验。
- 不实现代码生成；需求文档不直接生成实现。

## 2. 术语与不变量

| 术语 | 含义 |
|---|---|
| RequirementsDocument | 项目唯一的需求文档，结构化数据。 |
| UserModel / Persona | 想象中的具体用户：年龄、性别、职业、习惯、目标、痛点等。 |
| Function | 功能模块，例如“购物”。 |
| Operation | 用户的一次不可分割交互，例如“搜索”。 |
| Story | 一个场景下用户为实现目标进行的操作总和。 |
| InteractionSpec | 操作或故事的交互规格：状态、反馈、错误、加载、空状态、无障碍、文案。 |
| InteractionFlow | 故事层面按操作顺序组织的交互步骤。 |
| Screen | 功能模块下的界面结构：布局、组件、状态、设计引用、可访问性。 |
| UISpec | 界面规格集合：界面、组件、设计 token、资源和原型引用。 |
| DesignRef | 外部设计引用：Figma、组件库、设计 token、原型、资源。 |
| ImageAsset | 图片资产：界面稿、截图、线框、视觉参考、图标、插图、标注图；内容寻址。 |
| AssetRef | 文档中对图片资产的引用：asset id + hash + mime + 尺寸。 |
| ImageAnnotation | 图片标注：坐标、文本、关联操作/状态/界面。 |
| StageReview | 需求分析、交互设计、UI 设计的阶段评审记录。 |
| Draft | 可编辑的文档草案，带 revision 和 base_version。 |
| DocumentVersion | 已发布的不可变文档版本。 |
| OperationLog | 结构化操作的只追加日志。 |
| Conflict | 两个操作修改同一对象/字段且无法自动合并。 |
| RequirementsBaseline | 已批准的需求文档版本。 |
| ExternalDependency | 外部系统提供的能力，记录为依赖/假设，不是需求。 |

不变量：

1. 每个项目恰好一份需求文档；文档不能跨项目引用。
2. 已发布 DocumentVersion 不可变；变更产生新版本。
3. 草案有单调递增的 revision 和 base_version；每个结构化操作带 `op_id`、`base_revision`。
4. 用户、功能、故事、操作都有稳定 id；重命名不改 id。
5. 每个故事至少引用一个 UserModel 和一个 Operation。
6. Operation 归属一个 Function；Story 归属一个 Function。
7. Story 引用的 Operation 默认属于同一 Function；跨 Function 场景由多个 Story 通过链接表达，不硬塞进一个 Story。
8. 结构化数据是真相；渲染文档是投影；导出物不是真相。
9. Agent 只能通过结构化操作修改文档；不能直接改文本或版本快照。
10. 同一对象/字段的并发修改必须显式冲突；不允许 last-write-wins。
11. 已批准版本进入需求基线；基线引用具体版本。
12. 未批准的需求、讨论和证据留在 Issue；批准后进入需求文档。
13. 外部系统是依赖/约束/假设，不是跨项目需求。
14. 需求分析的批准由人负责；Agent 不能批准。
15. 文档、版本、操作日志和评审记录可追溯、可审计。

## 3. 模型

### 3.1 层级

> **已失效（2026-12-04）**：项目层不在需求文档内部。项目文档与需求文档是两个独立聚合（见文件头 2026-11-11 修订与 §0），
> `migrations/0035_remove_requirements_project_layer.sql` 已把 `background/goals/non_goals/constraints/risks/glossary` 从需求文档版本里删除。
> 当前载体：项目文档 = Arche 设计空间 `project/document` 对象（`docs/domain/model.md:26-30`）；需求 = Arche `requirement` 空间对象
> （`requirement-user` / `requirement-function` / `requirement-story` / `requirement-system` / `requirement-module`）。下面的层级仅作迁移前设计记录。

```text
Project
├─ ProjectDocument（Arche project/document）            ← 项目层在这里
│    ├─ positioning / background / goals / non_goals
│    ├─ constraints / risks / glossary
└─ RequirementsDocument
   ├─ users: UserModel[]
   └─ functions: Function[]
        ├─ operations: Operation[]
        │    └─ interaction: InteractionSpec
        ├─ stories: Story[]
        │    └─ interaction_flow: InteractionFlow
        └─ screens: Screen[]
             └─ ui: UISpec / DesignRef
```

### 3.2 UserModel（Persona）

```json
{
  "id": "persona-customer-zhang",
  "name": "张先生",
  "age": 35,
  "gender": "male",
  "occupation": "上班族",
  "habits": ["晚上下单", "先看评价"],
  "goals": ["快速找到商品", "确认到货时间"],
  "pain_points": ["搜索结果不准确", "退款进度不透明"],
  "permissions": ["只能看自己的订单"],
  "scenarios": ["通勤时浏览", "晚上下单"],
  "devices": ["手机"],
  "accessibility": ["字号偏大"],
  "evidence": ["访谈-2026-11-01", "工单-8812"],
  "confidence": "medium",
  "status": "draft|active|retired"
}
```

规则：

- Persona 是“想象中的具体的人”，但必须有证据锚点，不能是刻板印象。
- 每个项目 3–7 个主要 persona，分 primary / secondary / negative。
- Persona 与项目角色/权限是两个概念：persona 是具体的人，role 是系统权限。
- Persona 有版本和置信度；证据不足时标记低置信度。

### 3.3 Function（功能模块）

```json
{
  "id": "func-shopping",
  "name": "购物",
  "description": "浏览、搜索、加购、下单",
  "owner": "product-shopping",
  "status": "draft|active|deprecated",
  "operations": ["op-search", "op-add-to-cart", "op-checkout"],
  "stories": ["story-search-add-to-cart"],
  "screens": ["screen-search", "screen-product"]
}
```

规则：

- 功能是功能模块，不是单个页面或单个按钮。
- 功能有 owner；无主功能是风险。
- 功能可以拆分子功能，但不要过早层级化。

### 3.4 Operation（操作）

```json
{
  "id": "op-search",
  "function_id": "func-shopping",
  "name": "搜索",
  "description": "用户输入关键字并查看结果",
  "actor_user_ids": ["persona-customer-zhang"],
  "trigger": "用户在购物页发起搜索",
  "preconditions": ["用户在购物页"],
  "inputs": ["keyword"],
  "outputs": ["product_list"],
  "states": ["idle", "searching", "results", "empty", "error"],
  "exceptions": ["network_error", "invalid_keyword"],
  "permissions": ["所有已登录用户"],
  "side_effects": ["记录搜索日志"],
  "audit": ["搜索关键字不落个人敏感信息"],
  "interaction_id": "int-op-search",
  "status": "draft|active|deprecated"
}
```

规则：

- 操作粒度是**一次不可分割的用户交互**；“输入关键字 + 点击搜索”是一个操作，不拆成两个。
- 操作归属一个功能模块。
- 操作可以被多个故事引用。
- 操作必须声明 actor、trigger、inputs/outputs；复杂操作声明状态和异常。
- 操作不是实现步骤；不描述内部函数调用。

### 3.5 Story（故事）

```json
{
  "id": "story-search-add-to-cart",
  "function_id": "func-shopping",
  "title": "搜索商品并加入购物车",
  "user_ids": ["persona-customer-zhang"],
  "scenario": "客户想买某件商品",
  "goal": "找到商品并加入购物车",
  "preconditions": ["用户已登录"],
  "postconditions": ["商品在购物车"],
  "operation_ids": ["op-search", "op-add-to-cart"],
  "interaction_flow_id": "flow-story-search-add-to-cart",
  "screen_ids": ["screen-search", "screen-product"],
  "priority": "must",
  "source_issue_ids": ["issue-123"],
  "acceptance_notes": ["搜索结果相关", "加入购物车成功"],
  "status": "draft|review|approved|deprecated"
}
```

规则：

- 故事是一个场景下用户为实现目标进行的操作总和。
- 故事必须引用至少一个 UserModel 和至少一个 Operation。
- 故事的操作有序；同一操作可以在不同故事中复用。
- 故事默认在同一个功能模块内；跨功能场景由多个故事通过链接组成。
- 需求故事不是一句话模板；它包含场景、目标、前置/后置、操作序列和验收要点。

### 3.6 关系

```text
UserModel ──< Story >── Operation
                  │           │
                  └── Function ┘
```

- 一个用户可以有多个故事；
- 一个故事可以引用多个用户（例如客服和客户）；
- 一个故事引用多个操作；
- 一个操作可以被多个故事引用；
- 故事和操作都属于一个功能模块。

### 3.7 InteractionSpec（交互规格）

交互设计阶段为操作和故事补充用户侧的反馈和状态。

```json
{
  "id": "int-op-search",
  "operation_id": "op-search",
  "story_ids": ["story-search-add-to-cart"],
  "states": [
    {
      "state": "idle",
      "user_sees": "搜索框和热门推荐",
      "actions": ["输入关键字"],
      "transitions": ["searching"]
    },
    {
      "state": "searching",
      "user_sees": "加载指示",
      "actions": ["取消"],
      "transitions": ["results", "empty", "error"]
    },
    {
      "state": "results",
      "user_sees": "结果列表和筛选",
      "actions": ["筛选", "加入购物车"],
      "transitions": ["idle"]
    }
  ],
  "feedback": {
    "success": "...",
    "error": "...",
    "loading": "...",
    "empty": "...",
    "permission": "..."
  },
  "accessibility": ["键盘可达", "屏幕阅读器标签", "对比度", "焦点顺序"],
  "copy": {
    "title": "搜索",
    "placeholder": "输入商品",
    "errors": { "network_error": "网络异常，请重试" }
  },
  "prototype_ref": { "type": "figma|html|image", "ref": "..." },
  "status": "draft|review|approved"
}
```

规则：

- 每个操作在交互设计阶段应有 InteractionSpec，或显式标记“无需交互”。
- 交互状态必须覆盖操作的状态和异常：成功、失败、加载、空、权限不足。
- 交互不能改变操作语义；发现语义问题回到需求分析。
- 交互可以有原型引用，但原型不是真相。

### 3.8 InteractionFlow（交互流程）

故事层面把操作和交互状态串起来：

```json
{
  "story_id": "story-search-add-to-cart",
  "steps": [
    { "operation_id": "op-search", "interaction_state": "idle", "screen_id": "screen-search" },
    { "operation_id": "op-search", "interaction_state": "results", "screen_id": "screen-search" },
    { "operation_id": "op-add-to-cart", "interaction_state": "idle", "screen_id": "screen-product" },
    { "operation_id": "op-add-to-cart", "interaction_state": "added", "screen_id": "screen-product" }
  ],
  "status": "draft|review|approved"
}
```

规则：

- 交互流程按故事的操作顺序组织；
- 每一步引用操作、交互状态和界面；
- 流程必须覆盖故事的主路径和关键异常；
- 交互流程不能改变故事目标；发现故事问题回到需求分析。

### 3.9 Screen / UISpec（界面与 UI 规格）

UI 设计阶段为功能模块和故事补充界面结构。

```json
{
  "id": "screen-search",
  "function_id": "func-shopping",
  "name": "商品搜索页",
  "purpose": "让用户输入关键字并浏览结果",
  "layout": "顶部搜索框 + 筛选 + 结果列表",
  "components": ["search-bar", "filter-chips", "product-card"],
  "states": ["idle", "loading", "results", "empty", "error"],
  "operation_ids": ["op-search"],
  "story_ids": ["story-search-add-to-cart"],
  "design_system_refs": ["ds:search-bar@2.1", "ds:product-card@1.4"],
  "images": ["asset-screen-search-main"],
  "accessibility": ["触控目标 >= 44px", "对比度 AA", "焦点顺序"],
  "prototype_ref": { "type": "figma", "ref": "..." },
  "status": "draft|review|approved"
}
```

UISpec 是界面、组件、设计 token 和资源的集合：

```json
{
  "function_id": "func-shopping",
  "screens": ["screen-search", "screen-product"],
  "design_tokens": ["color.primary", "spacing.4", "font.body"],
  "component_refs": ["ds:search-bar@2.1", "ds:product-card@1.4"],
  "status": "draft|review|approved"
}
```

规则：

- 屏幕必须链接到至少一个操作或故事；无孤儿屏幕。
- UI 必须覆盖故事的主路径和关键异常；缺失状态是校验错误。
- UI 不能改变交互语义；发现交互问题回到交互设计。
- Foundry 存界面结构和外部设计引用，不存像素级视觉数据。
- 设计系统/组件引用必须可解析；不可解析时标记无效。

#### ImageAsset（图片资产）

```json
{
  "id": "asset-screen-search-main",
  "screen_id": "screen-search",
  "type": "mockup|screenshot|wireframe|reference|icon|illustration|annotation",
  "storage": {
    "provider": "s3",
    "key": "projects/.../assets/sha256/...",
    "hash": "sha256:...",
    "mime": "image/png",
    "width": 1440,
    "height": 900,
    "size_bytes": 123456
  },
  "alt_text": "商品搜索页：顶部搜索框、筛选标签和结果列表",
  "caption": "主界面稿 v3",
  "annotations": [
    {
      "id": "ann-1",
      "x": 0.12,
      "y": 0.08,
      "text": "搜索框",
      "operation_id": "op-search"
    }
  ],
  "source": { "type": "upload|figma|screenshot|generated", "ref": "..." },
  "sensitivity": "internal",
  "status": "draft|review|approved|superseded"
}
```

规则：

- 图片内容存对象存储；文档和 Postgres 只存引用、哈希、尺寸和标注。
- 图片按 SHA-256 内容寻址；替换图片产生新 asset，旧版本保留。
- 有意义的图片必须有 `alt_text`；图片不能是唯一的信息载体。
- 标注坐标归一化到 0–1，可关联操作、状态或界面。
- 允许 PNG/JPEG/WebP/SVG；SVG 必须清洗，禁止脚本和外部引用。
- 敏感图片设置 `sensitivity`，访问控制、脱敏和保留策略适用。
- 图片是视觉参考，不是行为真相；行为和状态仍以结构化规格为准。

### 3.10 三个阶段的文档组合

同一份需求文档在三个阶段逐步丰富：

```text
阶段 1 需求分析：
  users / functions / stories / operations

阶段 2 交互设计：
  + InteractionSpec / InteractionFlow

阶段 3 UI 设计：
  + Screen / UISpec / DesignRef
```

- 三个阶段共享同一个文档、同一套版本和草案机制。
- 每个阶段有独立评审和阶段版本快照。
- 下游阶段只能细化和实现上游阶段，不能静默改变上游语义。
- 发现上游问题时，回到对应阶段，不在下游打补丁。

## 4. 结构化操作

### 4.1 操作类型

| 操作 | 说明 |
|---|---|
| `user.add` / `user.update` / `user.remove` | 用户模型增删改 |
| `function.add` / `function.update` / `function.remove` | 功能模块增删改 |
| `operation.add` / `operation.update` / `operation.remove` | 操作增删改 |
| `story.add` / `story.update` / `story.remove` | 故事增删改 |
| `story.set_operations` | 设置故事的操作序列 |
| `story.link_user` / `story.unlink_user` | 故事与用户关联 |
| `operation.set_interaction` | 设置操作的交互规格 |
| `story.set_interaction_flow` | 设置故事的交互流程 |
| `screen.add` / `screen.update` / `screen.remove` | 界面增删改 |
| `screen.link_operations` / `screen.link_stories` | 界面关联操作和故事 |
| `screen.add_design_ref` | 添加设计系统、组件、原型或资源引用 |
| `asset.upload` | 上传图片资产，返回 asset id 和内容哈希 |
| `asset.replace` | 替换图片资产引用，产生新版本 |
| `screen.add_image` / `screen.remove_image` | 界面关联/移除图片 |
| `asset.annotate` | 添加/更新图片标注 |
| `asset.set_alt_text` | 设置图片替代文本 |
| `ui.set_design_tokens` | 设置 UI 设计 token |
| `stage.review` / `stage.approve` | 需求分析、交互设计、UI 设计的阶段评审和批准 |
| `document.get` | 读取当前草案或指定版本 |
| `document.diff` | 比较草案与版本、或两个版本 |
| `document.validate` | 校验结构和覆盖 |
| `draft.decide` | 批准或打回当前草案 revision；批准即发布新版本 |
| `approval.list` | 查看审批历史 |
| `conflict.list` / `conflict.resolve` | 查看和解决冲突 |

### 4.2 操作格式

```json
{
  "op_id": "op-7f3a...",
  "base_revision": 17,
  "type": "operation.add",
  "target": { "function_id": "func-shopping" },
  "payload": {
    "id": "op-search",
    "name": "搜索",
    "actor_user_ids": ["persona-customer-zhang"],
    "inputs": ["keyword"],
    "outputs": ["product_list"],
    "states": ["idle", "searching", "results", "empty", "error"]
  },
  "actor": { "kind": "agent", "id": "agent-analyst-1" },
  "idempotency_key": "..."
}
```

规则：

- `op_id` 全局唯一；重试使用同一 `op_id`，服务端幂等。
- `base_revision` 是操作基于的草案 revision；不等于当前 revision 时返回 409。
- `target` 明确对象；批量操作可选，但每个子操作有独立 id。
- 服务端按操作类型校验 schema、权限和引用完整性。
- 操作日志只追加；失败的操作也记录原因。

### 4.3 查询

- 按 id 读取用户、功能、故事、操作。
- 按功能列故事和操作。
- 按用户列相关故事。
- 按操作列引用它的故事。
- 全文/关键词搜索（投影，不是真相）。
- 读取指定版本或当前草案。

## 5. 人类文档

### 5.1 渲染

从结构化数据生成人类可读文档：

```text
# 需求文档：电商系统

## 1. 用户模型
### 张先生（persona-customer-zhang）
...

## 2. 功能：购物
### 2.1 操作
- 搜索（op-search）
- 加入购物车（op-add-to-cart）
### 2.2 故事
#### 搜索商品并加入购物车
- 用户：张先生
- 场景：...
- 目标：...
- 操作：搜索 → 加入购物车
### 2.3 交互流程
- 搜索 idle → 输入关键字 → searching → results
- 加入购物车 idle → added
### 2.4 界面与 UI 规格
- 商品搜索页（screen-search）：搜索框、筛选、结果列表
- 商品详情页（screen-product）：商品信息、加入购物车
- 设计引用：ds:search-bar@2.1、ds:product-card@1.4
- 图片：
  - 图片：商品搜索页主界面稿（asset-screen-search-main，主界面稿 v3）
  - 标注：搜索框 → 搜索操作
```

规则：

- 渲染是投影；修改必须通过结构化操作。
- 人类可以在渲染文档上评论、评审、批准，但不能直接改文本作为真相。
- 支持导出 Markdown/HTML/PDF，导出物明确标记为快照。
- 文档显示版本、草案 revision、校验状态和评审状态。
- 图片在渲染文档中以内联缩略图/灯箱显示，带 caption 和 alt text。
- 图片 diff 显示新增、替换、删除；替换时显示新旧哈希和并排对比。
- 图片下载/预览使用短期签名 URL，按项目权限和图片分类控制。

### 5.2 人类编辑

- 人类通过结构化编辑器（表单/表格/树）修改用户、功能、故事、操作。
- 编辑器使用同一套结构化操作和 revision。
- 人类不能绕过校验直接写入非法结构。
- Agent 和人类共用同一套操作和冲突规则。

## 6. 版本、草案、冲突

### 6.1 版本

- 文档有 `version`，从 1 开始；每次批准递增。
- DocumentVersion 保存完整结构化快照、`content_hash`、`source_revision`、批准人和批准意见。
- 已发布版本不可变；旧版本保留用于追溯。
- 唯一约束 `(project_id, version)` 和 `(project_id, source_revision)`：一个 revision 最多生成一个版本。
- 需求基线引用具体版本。

### 6.2 草案

- 每个项目一份当前共享草案，带 `revision` 和 `base_version`。
- `revision` 全局单调递增；每次结构化修改 +1。批准时不递增，下一次修改才递增。
- 草案从某个已批准版本派生；也可以是初始草案。
- 草案可编辑，不直接影响基线。
- 审批前必须通过校验。
- 草案可以放弃；放弃后回到 base_version 或新的草案。

### 6.3 多 Agent 并发

```text
Agent A: op 1 (base_revision 17) → 服务端应用到 revision 18
Agent B: op 2 (base_revision 18) → 服务端应用到 revision 19
Agent C: op 3 (base_revision 17) → 409，返回当前 diff
```

规则：

1. 服务端串行化操作，按 `base_revision` 检查。
2. 不同对象/字段的操作可以顺序应用。
3. 同一对象/字段的并发修改产生冲突：
   - 返回 409 和当前对象状态、冲突操作、diff；
   - Agent 重新读取、重放或请求人工决策；
   - 不允许 last-write-wins。
4. 可选：热点对象使用 ETag 或租约，减少冲突。
5. 操作日志支持审计和重放；重放不产生副作用。
6. 冲突解决写入日志，记录解决者和理由。

### 6.4 审批与发布

```text
draft revision R → validate → 人工审批 → 同一事务创建 version N
```

- 每一次修改都产生新的草案 revision；每个 revision 都必须审批。
- 批准和发布在同一事务中完成，不存在“已批准但未发布”的中间态。
- 拒绝只记录审批记录和意见，不生成版本；草案继续修改，revision 前进。
- 审批记录存 `project_id / revision / decision / actor / comment / content_hash / created_at`。
- 批准由人或授权角色完成；Agent 不能批准。
- 项目文档与需求文档各自审批：「先批项目层」现在指**先合入项目文档的合并请求**，再审批需求文档；两者是不同的聚合，不存在「一份 revision 里有项目层」的审批对象。没有 ApprovalScope，审批对象永远是当时的完整 revision。
- 发布失败不改变已发布版本。

### 6.5 阶段版本与评审

需求设计的三个阶段共享同一份文档，但有独立的阶段评审：

```text
阶段 1 需求分析：users / functions / stories / operations
  → 阶段评审 → 阶段版本快照 vN
阶段 2 交互设计：+ InteractionSpec / InteractionFlow
  → 阶段评审 → 阶段版本快照 vN+1
阶段 3 UI 设计：+ Screen / UISpec / DesignRef
  → 阶段评审 → 阶段版本快照 vN+2
```

规则：

- 每个阶段有独立的评审人、发现项和批准记录。
- 阶段版本是文档版本，不是另一份文档。
- 阶段批准后才能进入下一阶段。
- 下游发现上游问题，回到对应阶段；已经通过的阶段版本保留，但新版本会取代它作为当前基线。
- 最终 UI 设计批准的版本是完整设计基线。
- Agent 可以起草和检查每个阶段的内容，但不能批准任何阶段。

### 6.6 图片资产版本

- 图片内容按 SHA-256 内容寻址；文档版本引用具体 hash。
- 替换图片产生新 asset 和新的文档操作；旧 asset 保留，不覆盖。
- 同一图片引用被两个 Agent 并发替换时产生冲突，不能静默覆盖。
- 图片标注、alt text、caption 等元数据跟随文档 revision 和冲突规则。
- 已发布版本固定图片 hash；旧图片按保留策略归档。
- 移除图片只解除引用；物理删除按项目保留策略执行。

## 7. 需求设计三阶段流程

### 7.1 输入

- 项目文档（定位 / background / goals / non_goals / constraints / risks，Arche `project/document` 对象）；
- 已批准的需求/Issue；
- 用户研究、工单、数据、访谈；
- 外部依赖和约束；
- 历史决策和证据。

### 7.2 阶段 1：需求分析

```text
1. 建立/更新用户模型
   Agent 从证据提炼 persona，标注证据和置信度。

2. 建立功能结构
   识别功能模块，分配 owner。

3. 写故事
   从 persona 和场景出发，定义目标、前置/后置、优先级、来源 Issue。

4. 发现操作
   沿故事走查，提炼不可分割的用户交互；补状态、权限、异常、副作用。

5. 迭代
   操作暴露故事缺口，故事补充变体；用户模型补充新角色/约束。

6. 处理派生需求
   同项目内新建功能/操作/故事；外部系统记录为依赖/假设。

7. 校验
   结构、引用、覆盖、孤儿、ID、跨项目检查。

8. 阶段评审/批准
   产品、用户代表、技术、QA 评审；通过后形成阶段版本，进入交互设计。
```

输出：users、functions、stories、operations、阶段版本。

### 7.3 阶段 2：交互设计

输入：已通过的阶段 1 版本。

```text
1. 为每个操作建立 InteractionSpec
   状态、反馈、错误、加载、空、权限不足、无障碍、文案。

2. 为每个故事建立 InteractionFlow
   按操作顺序串联操作、交互状态和界面；覆盖主路径和关键异常。

3. 原型验证
   必要时用原型验证流程；原型引用不是真相。

4. 校验
   每个操作有交互规格或显式“无需交互”；状态覆盖操作状态和异常；
   无障碍要求明确；交互没有改变操作语义。

5. 阶段评审/批准
   交互设计师、产品、无障碍、技术、QA 评审；通过后进入 UI 设计。
```

输出：InteractionSpec、InteractionFlow、原型引用、阶段版本。

### 7.4 阶段 3：UI 设计

输入：已通过的阶段 2 版本。

```text
1. 建立 Screen
   每个故事/流程需要的界面；布局、组件、状态、用途。

2. 建立 UISpec
   界面集合、设计 token、组件引用、资源和原型引用。

3. 图片资产
   上传/关联界面稿、截图、线框、参考图、图标、插图；
   设置 alt text、caption 和标注；图片引用内容哈希。

4. 关联
   屏幕关联操作和故事；设计引用关联设计系统；图片关联屏幕和标注目标。

5. 校验
   每个故事有界面覆盖；每个屏幕至少关联一个操作/故事；
   设计引用可解析；图片引用可解析且有 alt text；
   可访问性和设计系统一致；UI 没有改变交互语义。

6. 阶段评审/批准
   设计负责人、品牌、前端、无障碍、产品评审；通过后形成完整设计基线。
```

输出：Screen、UISpec、DesignRef、最终设计基线。

### 7.5 派生需求

- 同项目派生：新建功能、操作、故事、交互规格或界面；链接 `derives_from` / `refines` / `depends_on`。
- 外部依赖：记录在需求的约束中，写清外部系统、负责人、状态、契约；不是跨项目需求。
- 新系统/新产品：由人类决定是否新建项目；当前项目记录提案/依赖。
- 派生需求不能静默扩大范围；独立走优先级和批准。
- 交互/UI 阶段发现的新需求回到阶段 1，不在下游直接补需求。

### 7.6 阶段门禁

| 阶段 | 门禁 |
|---|---|
| 需求分析 | 每条已批准需求有用户、功能、故事覆盖；每个故事有用户和操作；每个操作有 actor/trigger/inputs/outputs；用户模型有证据；无孤儿；外部依赖有状态 |
| 交互设计 | 每个操作有交互规格或显式无需交互；状态覆盖成功/失败/加载/空/权限；无障碍明确；交互未改变操作语义 |
| UI 设计 | 每个故事有界面覆盖；屏幕关联操作/故事；设计引用可解析；图片引用可解析且有 alt text；可访问性和设计系统一致；UI 未改变交互语义 |

### 7.7 失败回退

- 阶段 1 发现：本阶段修订；需求问题回到需求管理。
- 阶段 2 发现：交互问题本阶段修订；故事/操作问题回到阶段 1；需求问题回到需求管理。
- 阶段 3 发现：UI 问题本阶段修订；交互问题回到阶段 2；故事/操作问题回到阶段 1；需求问题回到需求管理。
- 连续多轮不收敛：拆分需求、缩小范围、补充调研或重写需求，不增加新阶段。

## 8. 校验规则

### 8.1 结构

- 文档必须有至少一个用户、一个功能。
- 用户 id、功能 id、故事 id、操作 id 唯一且稳定。
- 故事必须引用至少一个用户和一个操作。
- 操作必须归属一个功能；故事必须归属一个功能。
- 故事引用的操作默认属于同一功能。
- 不允许跨项目引用。
- 名称可以重复，但 id 不能重复。

### 8.2 质量

| 检查 | 处理 |
|---|---|
| 用户缺目标/痛点 | 警告 |
| 故事缺场景/目标 | 错误，阻止发布 |
| 操作缺 actor/trigger/inputs | 错误，阻止发布 |
| 孤儿操作（无故事引用） | 警告 |
| 孤儿故事（无用户/操作） | 错误 |
| 同一功能内重复操作名 | 警告 |
| 外部依赖无负责人/状态 | 警告或阻止，按风险 |
| 用户模型无证据 | 警告；低置信度 |
| 故事操作跨功能未说明 | 错误或警告 |

### 8.3 交互校验

- 每个操作有 InteractionSpec，或显式标记“无需交互”。
- 交互状态覆盖操作状态和异常：成功、失败、加载、空、权限不足。
- 每个故事有 InteractionFlow；流程步骤引用存在的操作、交互状态和界面。
- 流程覆盖故事主路径和关键异常。
- 无障碍要求明确：键盘、屏幕阅读器、对比度、焦点。
- 交互没有新增操作、角色或状态语义；发现语义问题回到阶段 1。
- 没有孤儿 InteractionSpec。

### 8.4 UI 校验

- 每个故事有界面覆盖；关键异常有对应界面状态。
- 每个屏幕至少关联一个操作或故事；没有孤儿屏幕。
- 屏幕状态覆盖交互状态。
- 设计系统、组件、原型和资源引用可解析；不可解析时标记无效。
- 图片引用可解析，hash 匹配；mime、尺寸和大小符合限制。
- 有意义的图片有 alt text；图片不是唯一的信息载体。
- SVG 必须清洗，禁止脚本和外部引用。
- 图片标注引用有效的操作、状态或界面。
- 敏感图片有分类、访问控制和保留策略。
- 可访问性要求满足；设计系统一致。
- UI 没有改变交互语义；发现交互问题回到阶段 2。
- 没有未处理的无效设计引用。

### 8.5 阶段发布校验

- 每个阶段发布前执行该阶段的完整校验；错误阻止发布，警告允许发布但记录。
- 阶段 1 只校验用户/功能/故事/操作；阶段 2 增加交互；阶段 3 增加 UI。
- 上一阶段已批准的版本不能被静默修改；变更走新版本。
- 校验结果带对象 id 和路径，供 Agent/人类定位。

## 9. 权限、角色与 Agent 边界

### 9.1 权限

- Viewer：读取文档和版本。
- Member：编辑草案（结构化操作）。
- Maintainer/Owner：评审、批准、发布。
- 全局 Admin：管理权限；不绕过业务评审。
- 图片上传/关联：Member 及以上；敏感图片需要分类和批准。
- 图片下载/预览：按项目角色和图片分类控制；使用短期签名 URL。
- Agent：通过结构化操作编辑草案；不能批准、不能发布（除非策略显式授权且留痕）。

### 9.2 阶段角色与批准

| 阶段 | 编辑主力 | 批准 | 评审 |
|---|---|---|---|
| 需求分析 | 产品/分析 Agent | 产品负责人/需求负责人 | 用户代表、技术、QA |
| 交互设计 | 交互设计师/Agent | 交互设计负责人/产品 | 无障碍、技术、QA |
| UI 设计 | UI 设计师/Agent | 设计负责人/品牌/产品 | 前端、无障碍 |

规则：

- 每阶段批准只覆盖该阶段内容；不能代替需求批准。
- 作者不能是唯一批准人；实现者不能是唯一评审者。
- Agent 可以在三个阶段起草和检查，但不能批准任何阶段。
- 阶段批准记录进入文档版本和操作日志。

### 9.3 Agent 边界

- Agent 可以：建立/更新 persona、添加功能/操作/故事、设置操作序列、编写交互规格和界面结构、上传/关联图片资产、设置 alt text 和标注、校验、生成 diff、发现缺口。
- Agent 不能：批准任何阶段、发布版本、创建项目、接受外部依赖、绕过校验、把敏感图片标记为公开。
- Agent 起草的内容标记来源和置信度；待确认内容不能写成事实。
- 实现者不能是唯一评审者；holdout/外部验证由独立方负责（如适用）。

### 9.4 审计

- 所有结构化操作、发布、批准、冲突解决写入操作日志和事件。
- 记录 actor、时间、base_revision、op_id、结果。
- 操作日志不可修改；修正通过新操作。

## 10. 附录

§10–§16（迁移前数据模型 DDL、旧 REST/MCP/CLI/Web 清单、追溯、与实现的关系、实施计划、验收标准、风险与待决问题）已移入 [RFC 0020 附录：设计历史、接口清单与实施计划](0020-requirements-subsystem-history.md)，节号保持不变。主文档从本节起只保留当前模型、规则与权限边界。
