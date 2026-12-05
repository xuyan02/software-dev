# RFC 0020 附录：设计历史、接口清单与实施计划

本文件承接[《RFC 0020：需求子系统》](0020-requirements-subsystem.md)的 §10–§16：迁移前的数据模型 DDL、旧 REST/MCP/CLI/Web 清单、追溯、与实现的关系、实施计划、验收标准与风险。这些内容只在回答「当初为什么这样设计」时有用；当前模型与不变量留在主文档，节号保持不变。

### 0. 结论（2026-11-09，历史版本，已被上面的修订版取代）

以下是 2026-11-11 修订前的结论清单，模型是「项目层 + 需求层两个聚合、项目层含 background/goals/
non_goals/constraints/risks」，第 2-4 条与上面的修订版（只有项目文档与需求文档两个独立聚合，需求文档
以《需求文档写作说明书》为准）不一致。保留在这里只是为了记录修订过程，不要按它实现。

核心决定：

1. **一个项目一份需求文档。** 文档属于项目，不存在跨项目需求，也不存在项目之外的需求。
2. **两个维度：用户和功能。** 用户是用户模型（persona）；功能是功能模块。
3. **每个功能下面有故事和操作两个维度。** 操作归属功能模块；故事引用用户和操作。
4. **操作是用户的一次不可分割交互。** 例如“搜索”：输入关键字和点击搜索按钮是交互概念，在操作层面不区分。
5. **故事是一个场景下用户为实现一个目标进行的操作的总和。** 故事有场景、目标、用户、操作序列和优先级。
6. **用户模型是想象中的具体的人。** 包含姓名、年龄、性别、职业、爱好、习惯、目标、痛点、权限、场景、证据和置信度，不是抽象角色。
7. **结构化数据是唯一真相。** 人类文档由结构化数据渲染生成；Agent 不编辑文档文本，只发结构化操作。
8. **文档有版本、草案和操作日志。** 已发布版本不可变；编辑在草案上进行；草案带 revision 和 base_version。
9. **多 Agent 并发采用乐观并发和显式冲突。** 不同对象可顺序应用；同一对象/字段冲突返回 409 和 diff；不允许 last-write-wins 静默覆盖。
10. **Issue 管理未批准候选。** 需求文档的批准版本是需求基线；未批准的需求、讨论和证据留在 Issue。
11. **没有跨项目需求。** 外部系统是当前需求的依赖、约束或假设，不是另一个项目的需求；新系统/新产品由人类决定是否新建项目。
12. **Agent 默认做需求分析。** Agent 建立和更新用户模型、写故事、发现操作、检查覆盖；人类评审和批准。
13. **需求设计的三个阶段都写在同一个需求文档里。** 需求分析产出用户/功能/故事/操作；交互设计产出交互规格和交互流程；UI 设计产出界面和 UI 规格。三个阶段各自评审，但文档只有一个。
14. **文档是项目产物。** 它进入产物血缘，可被基线、变更和下游设计引用。
15. **交互和 UI 是文档的结构化维度。** 每个操作可以有交互规格；每个故事可以有交互流程；每个功能可以有界面；界面引用设计系统、组件和原型，不把像素数据塞进文档。
16. **阶段评审是文档版本的一部分。** 每个阶段通过后形成阶段评审记录和版本快照；下游发现上游问题，回到对应阶段，不在下游打补丁。
17. **交互/UI 设计不能改变已批准的需求分析。** 发现需求问题回到需求分析/需求管理；交互和 UI 只细化和实现已批准的用户、功能、故事、操作。
18. **像素级设计工具不进入 Foundry。** Foundry 管结构化规格、界面结构和外部设计引用；具体视觉稿可以在 Figma 等工具中完成。
19. **UI 设计支持图片。** 界面可以关联界面稿、截图、线框、视觉参考、图标、插图和标注图；图片存对象存储，按 SHA-256 内容寻址，文档只存引用、元数据、标注和版本哈希。
20. **图片是补充，不是行为真相。** 行为、状态和交互规则仍以结构化规格为准；图片帮助评审视觉和布局，不能替代结构化需求。


## 0. 结论（2026-11-09 清单，已被下面 2026-11-11 修订版取代）

> 这一节是 2026-11-09 的清单，保留下来记录修订过程。它的第 2-4 条（「一个项目一份需求文档、文档分两层」、
> 项目层字段 background/goals/non_goals/constraints/risks、「没有独立的 ProjectBrief」）与 2026-11-11
> 修订版（项目文档与需求文档是两个独立聚合）相反，不要按它实现；当前真相是 Arche `requirement` 空间对象
> （见下面的修订版 §0 与「实现状态」）。

系统为每个项目维护**唯一的“需求文档”**。它是项目层和需求层的结构化真相：人类看到的是渲染后的文档，Agent 操作的是结构化对象。

核心决定：

1. **一个项目一份需求文档。** 文档属于项目，不存在跨项目需求，也不存在项目之外的需求。
2. **文档分两层。** 项目层回答“为什么做、边界是什么、怎样算成功”；需求层回答“为谁做、做什么、怎样算做到”。
3. **项目层字段。** background（context、problems）、goals、non_goals、constraints、risks。没有独立的 ProjectBrief。
4. **需求层两个维度：用户和功能。** 用户是用户模型（persona）；功能是功能模块。
5. **每个功能下面有故事和操作两个维度。** 操作归属功能模块；故事引用用户和操作。
6. **操作是用户的一次不可分割交互。** 例如“搜索”：输入关键字和点击搜索按钮是交互概念，在操作层面不区分。
7. **故事是一个场景下用户为实现一个目标进行的操作的总和。** 故事有场景、目标、用户、操作序列和优先级。
8. **用户模型是想象中的具体的人。** 包含姓名、年龄、性别、职业、爱好、习惯、目标、痛点、权限、场景、证据和置信度，不是抽象角色。
9. **结构化数据是唯一真相。** 人类文档由结构化数据渲染生成；Agent 不编辑文档文本，只发结构化操作。
10. **每次修改都要审批。** 任何修改产生新的草案 revision；只有被批准的 revision 才能发布为不可变版本。批准和发布在同一事务中完成。
11. **先批项目层，再批整体。** 第一次审批可以只包含项目层，形成项目基线；第二次审批在加入需求层后进行。审批不区分 scope，审批对象永远是当时的完整 revision。
12. **多 Agent 并发采用乐观并发和显式冲突。** 不同对象可顺序应用；同一对象/字段冲突返回 409 和 diff；不允许 last-write-wins 静默覆盖。
13. **Issue 管理未批准候选。** 需求文档的批准版本是需求基线；未批准的需求、讨论和证据留在 Issue。
14. **没有跨项目需求。** 外部系统是当前需求的依赖、约束或假设，不是另一个项目的需求；新系统/新产品由人类决定是否新建项目。
15. **Agent 默认做需求分析。** Agent 建立和更新项目层、用户模型、写故事、发现操作、检查覆盖；人类评审和批准。
16. **需求设计的三个阶段都写在同一个需求文档里。** 需求分析产出项目层、用户/功能/故事/操作；交互设计产出交互规格和交互流程；UI 设计产出界面和 UI 规格。三个阶段各自评审，但文档只有一个。
17. **文档是项目产物。** 它进入产物血缘，可被基线、变更和下游设计引用。
18. **交互和 UI 是文档的结构化维度。** 每个操作可以有交互规格；每个故事可以有交互流程；每个功能可以有界面；界面引用设计系统、组件和原型，不把像素数据塞进文档。
19. **阶段评审是文档版本的一部分。** 每个阶段通过后形成审批记录和版本快照；下游发现上游问题，回到对应阶段，不在下游打补丁。
20. **交互/UI 设计不能改变已批准的需求分析。** 发现需求问题回到需求分析/需求管理；交互和 UI 只细化和实现已批准的用户、功能、故事、操作。
21. **像素级设计工具不进入 Foundry。** Foundry 管结构化规格、界面结构和外部设计引用；具体视觉稿可以在 Figma 等工具中完成。
22. **UI 设计支持图片。** 界面可以关联界面稿、截图、线框、视觉参考、图标、插图和标注图；图片存对象存储，按 SHA-256 内容寻址，文档只存引用、元数据、标注和版本哈希。
23. **图片是补充，不是行为真相。** 行为、状态和交互规则仍以结构化规格为准；图片帮助评审视觉和布局，不能替代结构化需求。


## 10. 数据模型

```sql
create table requirements_documents (
  id            uuid primary key,
  project_id    uuid not null unique references projects (id),
  current_version integer not null default 0,
  status        text not null,
  created_at    timestamptz not null default now(),
  updated_at    timestamptz not null default now()
);

create table requirements_document_versions (
  id               uuid primary key,
  document_id      uuid not null references requirements_documents (id),
  version          integer not null,
  body             jsonb not null,
  content_hash     text not null,
  source_revision  bigint,
  created_by       uuid not null references accounts (id),
  approved_by      uuid references accounts (id),
  approval_comment text,
  created_at       timestamptz not null default now(),
  published_at     timestamptz,
  unique (document_id, version),
  unique (document_id, source_revision)
);

create table requirements_document_drafts (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  revision      integer not null default 0,
  base_version  integer not null default 0,
  content       jsonb not null,
  updated_at    timestamptz not null default now()
);

create table requirements_operations (
  id            bigserial primary key,
  draft_id      uuid not null references requirements_document_drafts (id),
  op_id         uuid not null,
  base_revision integer not null,
  type          text not null,
  target        jsonb not null,
  payload       jsonb not null,
  actor         jsonb not null,
  result        text not null,
  error         text,
  applied_at    timestamptz not null default now(),
  unique (draft_id, op_id)
);

create table requirements_document_approvals (
  id            uuid primary key,
  project_id    uuid not null references projects (id) on delete cascade,
  revision      bigint not null,
  decision      text not null check (decision in ('approved', 'rejected')),
  actor_id      uuid not null references accounts (id),
  comment       text,
  content_hash  text not null,
  created_at    timestamptz not null default now(),
  unique (project_id, revision, decision)
);

create index requirements_operations_draft_idx
  on requirements_operations (draft_id, id);
create index requirements_versions_document_idx
  on requirements_document_versions (document_id, version);

-- 交互规格和界面是文档内容的投影表，便于查询和校验；
-- 真相仍在文档草案/版本 JSON 和操作日志中。
create table requirements_interactions (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  operation_id  uuid not null,
  story_id      uuid,
  spec          jsonb not null,
  status        text not null,
  updated_at    timestamptz not null default now()
);

create table requirements_screens (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  function_id   uuid not null,
  name          text not null,
  layout        jsonb not null default '{}'::jsonb,
  components    jsonb not null default '[]'::jsonb,
  states        jsonb not null default '[]'::jsonb,
  accessibility jsonb not null default '[]'::jsonb,
  status        text not null,
  updated_at    timestamptz not null default now()
);

create table requirements_design_refs (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  screen_id     uuid references requirements_screens (id),
  type          text not null,
  ref           text not null,
  hash          text,
  status        text not null,
  created_at    timestamptz not null default now()
);

create table requirement_assets (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  type          text not null,
  storage_provider text not null,
  storage_key   text not null,
  content_hash  text not null,
  mime_type     text not null,
  width         integer,
  height        integer,
  size_bytes    bigint,
  alt_text      text,
  caption       text,
  sensitivity   text not null default 'internal',
  source        jsonb not null default '{}'::jsonb,
  status        text not null,
  created_by    jsonb not null,
  created_at    timestamptz not null default now(),
  unique (document_id, content_hash)
);

create table requirement_asset_links (
  id            uuid primary key,
  asset_id      uuid not null references requirement_assets (id),
  screen_id     uuid references requirements_screens (id),
  operation_id  uuid,
  story_id      uuid,
  role          text not null,
  created_at    timestamptz not null default now()
);

create index requirement_asset_links_asset_idx
  on requirement_asset_links (asset_id, role);

create table requirement_asset_annotations (
  id            uuid primary key,
  asset_id      uuid not null references requirement_assets (id),
  x             numeric(5,4) not null,
  y             numeric(5,4) not null,
  text          text not null,
  operation_id  uuid,
  state         text,
  created_by    jsonb not null,
  created_at    timestamptz not null default now()
);

create index requirement_assets_document_idx
  on requirement_assets (document_id, content_hash);

create table requirements_stage_reviews (
  id            uuid primary key,
  document_id   uuid not null references requirements_documents (id),
  stage         text not null,
  version       integer,
  status        text not null,
  reviewers     jsonb not null default '[]'::jsonb,
  findings      jsonb not null default '[]'::jsonb,
  approved_by   jsonb,
  created_at    timestamptz not null default now(),
  decided_at    timestamptz
);
```

说明：

- 草案和版本用 JSONB 保存结构化快照；操作日志是增量真相，快照用于读取和重放校验。
- 图片内容在对象存储；`requirement_assets` 只存元数据、哈希、尺寸、alt text、分类和链接。
- 大文档可以拆投影表（用户、功能、故事、操作）用于查询；投影可重建。
- 文档与 Artifact/血缘的关联**尚未可实施**：`artifact_id` 依赖的 `artifacts` / `artifact_edges` / `baselines` 都只是 RFC 0009 的提案，`migrations/` 里没有创建；当前追溯只走 `task_links`（见 §13）。

## 11. API、MCP、CLI、Web

### 11.1 REST

```text
GET    /api/v1/projects/{project}/requirements-document
GET    /api/v1/projects/{project}/requirements-document/versions
GET    /api/v1/projects/{project}/requirements-document/versions/{v}
GET    /api/v1/projects/{project}/requirements-document/draft
GET    /api/v1/projects/{project}/requirements-document/interactions?operation={id}
GET    /api/v1/projects/{project}/requirements-document/screens?function={id}
POST   /api/v1/assets
GET    /api/v1/assets/{id}
POST   /api/v1/screens/{id}/images
DELETE /api/v1/screens/{id}/images/{asset}
POST   /api/v1/assets/{id}/annotations
POST   /api/v1/projects/{project}/requirements-document/draft/operations
POST   /api/v1/projects/{project}/requirements-document/draft/validate
POST   /api/v1/projects/{project}/requirements-document/draft/stages/{stage}/review
POST   /api/v1/projects/{project}/requirements-document/draft/stages/{stage}/approve
GET    /api/v1/projects/{project}/requirements-document/draft/approvals
POST   /api/v1/projects/{project}/requirements-document/draft/approvals
POST   /api/v1/projects/{project}/requirements-document/draft/abandon
GET    /api/v1/projects/{project}/requirements-document/diff?from=&to=
GET    /api/v1/projects/{project}/requirements-document/conflicts
POST   /api/v1/projects/{project}/requirements-document/conflicts/{id}/resolve
```

### 11.2 MCP

- `reqdoc.get` / `reqdoc.draft`
- `reqdoc.user.add|update|remove`
- `reqdoc.function.add|update|remove`
- `reqdoc.operation.add|update|remove`
- `reqdoc.story.add|update|remove`
- `reqdoc.story.set_operations`
- `reqdoc.operation.set_interaction`
- `reqdoc.story.set_interaction_flow`
- `reqdoc.screen.add|update|remove`
- `reqdoc.screen.link_operations|link_stories`
- `reqdoc.screen.add_design_ref`
- `reqdoc.asset.upload`
- `reqdoc.asset.attach` / `reqdoc.asset.detach`
- `reqdoc.asset.annotate`
- `reqdoc.asset.set_alt_text`
- `reqdoc.screen.add_image` / `reqdoc.screen.remove_image`
- `reqdoc.validate`
- `reqdoc.diff`
- `reqdoc.conflict.list`
- `reqdoc.stage.review` / `reqdoc.stage.approve`（approve 仅人类/授权角色）
- `reqdoc.decide_draft`（仅人类/授权角色；approve 即发布）
- `reqdoc.approvals`

MCP 调用带项目、actor 和 idempotency key；Agent 不能批准/发布，除非策略显式授权。

### 11.3 CLI

```bash
foundry reqdoc get <project>
foundry reqdoc user add <project> --file persona.json
foundry reqdoc function add <project> --name "购物"
foundry reqdoc operation add <project> --function func-shopping --file op.json
foundry reqdoc operation interaction <project> --operation op-search --file interaction.json
foundry reqdoc story add <project> --function func-shopping --file story.json
foundry reqdoc story interaction-flow <project> --story story-search-add-to-cart --file flow.json
foundry reqdoc screen add <project> --function func-shopping --file screen.json
foundry reqdoc asset upload <project> --screen screen-search --file mockup.png
foundry reqdoc asset annotate <project> --asset asset-screen-search-main --file annotation.json
foundry reqdoc validate <project>
foundry reqdoc stage review <project> --stage interaction
foundry reqdoc stage approve <project> --stage interaction
foundry reqdoc diff <project> --from 2 --to draft
foundry reqdoc decide <project> --decision approved
```

### 11.4 Web

- 渲染文档：用户模型、功能、故事、操作、交互规格、交互流程、界面、UI 规格、追溯、术语表。
- 结构化编辑器：增删改用户/功能/故事/操作/交互/界面，设置操作序列和交互流程。
- 阶段视图：需求分析、交互设计、UI 设计各自的状态、评审和批准。
- 图片：上传、关联界面、内联缩略图/灯箱、caption、alt text、标注、替换 diff、下载/预览。
- 图片 diff：新增、替换、删除；并排显示新旧版本和哈希。
- 版本与 diff：草案 vs 版本、版本 vs 版本、阶段版本 diff。
- 评审与批准：发现项、评论、阶段批准。
- 冲突：显示冲突对象、当前值、双方操作、解决入口。
- 校验：错误和警告定位到对象；按阶段显示校验结果。

## 12. 追溯与集成

### 12.1 追溯

```text
Issue / 来源
  → RequirementsDocument（用户/功能/故事/操作）
  → InteractionSpec / InteractionFlow
  → Screen / UISpec / DesignRef / ImageAsset
  → 架构/契约
  → Task / 测试 / 发布
```

- 文档版本**不是** Artifact：`artifacts` / `artifact_edges` 从未被创建（见 §13），追溯只走 `task_links` 与 Arche 的 commit/qname。若要引入 Artifact 血缘，必须先落 [RFC 0009](0009-artifact-lineage-baselines-and-change.md) 的迁移。
- 故事和操作可以被下游设计、任务和测试引用。
- 操作 → 交互规格 → 界面形成追溯链；界面必须能追溯到操作和故事。
- 图片资产按内容哈希进入文档版本；图片与屏幕、故事、操作关联，可追溯。
- Issue 保留未批准候选和来源；文档保留已批准的结构化需求。

### 12.2 外部依赖

- 外部系统记录为 `assumption` / `constraint` / `dependency`。
- 记录外部系统、能力、负责人、状态、契约、风险。
- 不是跨项目需求；不创建、不管理其他项目的需求。

### 12.3 需求变更

- 已发布版本不可变；变更在草案上进行。
- 变更评审通过后发布新版本；旧版本保留。
- 变更影响下游设计/任务/测试时，通过血缘传播。
- 需求基线引用具体版本。
- 变更传播按阶段：
  - 需求/用户/功能/故事/操作变更 → 作废交互和 UI 阶段版本；
  - 交互变更 → 作废 UI 阶段版本；
  - UI 变更 → 如果只影响视觉，在 UI 阶段解决；如果影响行为，回到交互；
  - 任一阶段发现上游语义问题，回到对应阶段，不在下游打补丁。

## 13. 与现有实现的关系

- 现有 Issue 继续作为问题空间和未批准候选。
- 早期 Requirement 聚合已删除；`work_items` 表由迁移 `0028_drop_work_items.sql` 删除，不保留兼容视图。存量数据丢弃。
- `documents` 表**不能**当渲染投影：它在 `migrations/0001_init.sql` 建表后没有任何读写方
  （只有项目删除时的 `delete from documents where project_id = $1`），需求文档相关表已在
  `migrations/0067_drop_anchor_documents.sql` drop。当前结构化真相是 Arche `requirement` 空间对象。
- 图片资产使用对象存储适配器（`crates/adapters/storage`）；Foundry 存哈希、尺寸、alt text、分类和引用，不存二进制。
- 现有 Workflow 的“AST 真相 + 草案 revision + 冲突不自动合并”模式可直接复用。
- 交互设计和 UI 设计并入同一需求文档，不另建文档；阶段评审和版本链复用同一套机制。
- 外部设计工具（Figma、设计系统、原型、资源）作为 `DesignRef` 接入；Foundry 不复制像素数据。
- 追溯使用现有的 `task_links`（`migrations/0013_task_links.sql`）：通用 `links` 表已由
  `migrations/0075_drop_decisions_and_links.sql` 删除，`artifact_edges` 也从未被创建
  （见 RFC 0009 §12 的现状对照），两者都不能作为追溯来源。
- 现有权限模型扩展为文档编辑/评审/批准。
- 迁移策略：**没有迁移**。早期 Requirement 聚合与文档聚合都已随表删除（`0028`、`0067`），
  没有可导入的旧数据、也没有兼容视图；需求以 Arche `requirement` 空间对象承载，评审与合入走设计空间
  合并请求。因此不存在「先只读导入现有 Requirement、旧数据保留」这一步——照它实现会去读一张已经被
  drop 的表，并重建一份与 Arche 对象并行的可写副本（见本节前三条与「实现状态」）。

## 14. 实施计划

### 阶段 0：Arche 对象模型与评审接线（已按此实现）

> 本节原先写的是「建表 + 把现有 Requirement 迁移为只读快照」。该模型已不存在：没有文档聚合表、
> 没有可迁移的旧数据（`0028_drop_work_items.sql`、`0067_drop_anchor_documents.sql` 已 drop）。
> 阶段 0 的实际内容是 Arche `requirement` 空间的读写、设计空间合并请求与评审门禁的接线。

- Arche `requirement` 空间的对象与字段（`projects/arche/help/requirement-*.md`）；
- 评审与合入走需求空间合并请求（人类审批 + 快进合入）；
- 出口标准：需求对象经 Arche / 需求空间合并请求可读可改，`task_links` 与历史评论仍可查。

### 阶段 1：需求分析结构化操作

- user/function/operation/story 增删改；set_operations；校验。
- 幂等、revision、409。
- 出口标准：Agent 可以通过 MCP 完整编辑用户/功能/故事/操作。

### 阶段 2：需求分析渲染与评审

- 人类文档渲染、diff、校验定位、阶段评审/批准/发布。
- 出口标准：人类可以阅读、评审、批准需求分析阶段版本。

### 阶段 3：交互设计

- InteractionSpec、InteractionFlow、交互操作、交互校验、原型引用。
- 阶段评审和版本。
- 出口标准：每个操作和故事有交互规格或显式无需交互；交互状态覆盖完整。

### 阶段 4：UI 设计

- Screen、UISpec、DesignRef、设计系统/组件/资源引用、UI 校验。
- 图片资产：对象存储、上传、内容寻址、缩略图、标注、替换、渲染、diff、访问控制。
- 阶段评审和最终设计基线。
- 出口标准：每个故事有界面覆盖；设计引用可解析；图片引用可解析且有 alt text；可访问性和设计系统一致。

### 阶段 5：并发与冲突

- 多 Agent 并发、冲突检测、冲突解决、操作重放。
- 出口标准：多个 Agent 同时编辑不同阶段不丢数据，冲突可见可解决。

### 阶段 6：需求设计助手

- Agent 自动草拟 persona、故事、操作、交互规格、界面结构；覆盖检查、派生需求建议、外部依赖记录。
- 出口标准：Agent 能完成一次端到端需求设计，人类只做评审和决策。

## 15. 验收标准

> 第 1–19 条按「数据库文档聚合 + 一份需求文档」的模型写，随 0067 与 Arche 对象化失效
> （§13 与「实现状态」写了实际模型）：平台不提供文档聚合，也没有「文档有版本、草案 revision 和
> 操作日志」这类读者可验收的接口。当前有效的验收目标是 §14 阶段 0 的出口标准（需求对象经 Arche /
> 需求空间合并请求可读可改）与 §11 修订版结论；下面 1–19 条保留为设计历史。

1. 每个项目恰好一份需求文档；没有跨项目需求。
2. 文档有用户、功能、故事、操作四个结构化对象和稳定 id。
3. 操作粒度是一次不可分割交互；故事是场景下操作的总和。
4. Agent 通过结构化操作编辑，不直接改文本。
5. 人类文档由结构化数据渲染生成；导出物标记为快照。
6. 文档有版本、草案 revision 和操作日志；已发布版本不可变。
7. 多 Agent 并发时，冲突返回 409 和 diff；不允许 last-write-wins。
8. 发布前校验结构、引用、覆盖、孤儿和跨项目；错误阻止发布。
9. 批准由人完成；Agent 不能批准/发布（除非显式授权并留痕）。
10. 需求文档版本进入产物血缘；可追溯到 Issue、设计、任务、测试、发布。
11. 外部依赖记录为假设/约束/依赖，不是跨项目需求。
12. 版本、草案、操作和评审可审计、可重放。
13. 交互规格和交互流程写在同一个需求文档里；每个操作/故事有交互覆盖或显式无需交互。
14. 界面和 UI 规格写在同一个需求文档里；每个故事有界面覆盖；设计引用可解析。
15. 需求分析、交互设计、UI 设计各有阶段评审和阶段版本；下游不能静默改变上游语义。
16. 最终 UI 设计批准的版本是完整设计基线；三个阶段共享一份文档。
17. UI 设计支持图片资产：上传、关联界面、内容寻址、alt text、caption 和标注。
18. 图片在渲染文档中可查看，diff 显示新增/替换/删除。
19. 图片引用可解析；SVG 清洗；敏感图片有分类和访问控制。
20. 图片是补充，不是行为真相；结构化规格仍是需求和交互的真相。

## 16. 风险与待决问题

| 风险 / 问题 | 说明 | 建议 |
|---|---|---|
| 粒度争议 | 操作和故事边界不清 | 明确“一次不可分割交互”和“场景目标”；评审校准 |
| 跨功能故事 | 一个场景跨多个功能模块 | 默认拆成多个故事并链接；不强行合并 |
| Persona 质量 | 虚构、刻板印象 | 证据锚点、置信度、用户验证 |
| 文档膨胀 | 功能/故事/操作过多 | 分层、搜索、投影、归档；发布前校验 |
| 并发冲突 | 多 Agent 同时编辑 | 乐观并发、对象级冲突、操作日志、可选租约 |
| 迁移成本 | 旧 Requirement / ProjectBrief 数据 | 直接丢弃并删除表；当前为早期环境，无生产数据 |
| 评审负担 | 文档太长 | diff、校验定位、按功能评审 |
| 交互/UI 结构过重 | 结构化文档难以表达视觉细节 | 只存结构、状态和外部引用；视觉稿在 Figma 等工具 |
| 阶段混杂 | 交互/UI 内容过早进入需求分析 | 阶段状态和校验隔离；阶段批准后才进入下一步 |
| 设计引用失效 | 设计系统/组件/原型变更 | 引用可解析校验；失效标记；版本固定 |
| 屏幕覆盖不足 | 故事有流程但无界面 | UI 阶段校验故事→屏幕覆盖 |
| 图片敏感内容 | 截图/稿含客户数据或密钥 | 分类、脱敏、访问控制、保留策略 |
| 图片体积/成本 | 大量高分辨率图片 | 压缩、缩略图、大小限制、对象存储生命周期 |
| SVG 安全 | SVG 可含脚本/外部引用 | 清洗、禁止脚本和外部引用 |
| 图片引用失效 | 资产被删或迁移 | 哈希校验、失效标记、保留策略 |
| alt text 质量 | 图片不可访问 | 必填、评审检查、图片不是唯一信息载体 |
| 外部依赖遗漏 | 未记录外部系统 | 校验和评审检查依赖字段 |
| 批准权限 | Agent 越权 | 策略强制、审计、职责分离 |

**待决问题**：

1. 草案是项目共享一份，还是每个 Agent 一份再合并？当前建议共享一份 + revision。
2. 是否需要批量操作？建议支持，但每个子操作有独立 id。
3. 渲染格式是 Markdown 还是 HTML？建议 Markdown 为默认，HTML/PDF 为导出。
4. 旧 Requirement 聚合和 ProjectBrief 数据已丢弃并删除表，不保留兼容视图。
5. 验收场景和 holdout 放在需求文档还是下游测试？建议故事带验收要点，完整场景和 holdout 在下游测试/验证。
6. 用户模型是否需要独立的生命周期（draft/active/retired）？建议需要。
7. 跨功能故事是否允许一个故事引用多个功能的操作？当前建议默认不允许，用链接组合。
8. 三个阶段是共享一个文档版本链，还是每阶段独立发布版本？当前建议阶段版本快照，同一文档。
9. 屏幕是否允许跨功能复用？建议组件复用，屏幕归主功能。
10. 外部设计引用支持哪些类型？建议 Figma、组件库、原型、资源 URL + 哈希。
11. 交互/UI 是否允许 Agent 直接生成原型？建议生成结构和引用，视觉稿由人确认。
12. 图片支持哪些格式和大小限制？建议 PNG/JPEG/WebP/SVG（SVG 清洗），单图上限按项目配置。
13. 缩略图是否由 Foundry 生成？建议异步生成并缓存，原图存对象存储。
14. 外部 Figma 引用和上传图片如何统一？建议都作为 `DesignRef`/`ImageAsset`，文档只存引用。
15. AI 生成图片是否标注？建议记录生成工具/模型版本和人工确认状态。
