# 交互空间与交互对象设计记录

- 日期：2026-11-28
- 状态：交互空间、对象清单、InteractionElement 字段已确认；Command/Mode 并入 InteractionElement，Prompt 删除；System 用 top_level + entry（entry 可指向任意交互对象）；InteractionSystemEntry 删除；Flow 对象化并用功能名命名；FlowDirectory 组织 Flow；Dialog 顶级 + modal；Mode.commands 只列父命令；Arche 实现未开始
- 整理版本：`2026-11-28-interaction-space-v1.md`
- 参与：用户 + Claude

> **本文件是讨论记录，不是现行模型。** 它按时间追加，多组数字与形态在正文里互相否定，读它的人无法
> 从任何一段确认当前设计。现行答案以这三个地方为准：
>
> | 主题 | 现行答案 | 权威位置 |
> | --- | --- | --- |
> | 对象清单与总数 | `ObjectKind` 的变体（当前 49 种，其中交互 7 种、项目 2 种） | `projects/arche/docs/design.md` §4、`ObjectKind` |
> | element kind | `InteractionElementKind::ALL`（当前 37 种：29 基本元素 + 6 容器 + command / mode），page / panel / dialog / menu / notification / tooltip 都是 element kind | `docs/design.md` §4.6、`arche help interaction` |
> | Flow | 独立的 `InteractionFlow` 对象（`interaction/system/<system>/flow/<name>`），内容在它的 `description`；`InteractionFlowRoot` 只作为入口容器 | `docs/design.md` §4.6 |
> | System 入口 | 单个 `entry: SymbolHash`，可指向任意交互对象；没有 `entries` / `entry_points` 列表 | `docs/design.md` §6.3 |
> | InteractionElement 字段 | `common` + 按 kind 拆分的 `data`，没有 `properties` | `2026-11-28-interaction-space-v1.md` §11 |
>
> 下面各节的数字、旧字段形状与「取代」关系保留为历史；需要引用时请引用上表指向的位置。

## 背景

现有 Arche 把 `RequirementInteraction` 放在功能下面，只有 `description` 和 `ui` 两个字段。它的定义是“功能内部的一次操作、观察、展示或提示”，但实际使用时既像 UI 步骤，又带 HTML，又没有和故事建立追溯，导致：

- 交互对象和功能边界重叠
- UI 布局和业务行为混在一个对象里
- 一个功能只能挂一套交互，无法同时表达 Web 和 CLI
- 交互没有独立生命周期、评审角色和校验规则

讨论后确认：交互对象是**用户可感知的接口单位**，不是功能内部的步骤，也不是故事步骤。交互设计应该从需求空间分离出来，形成独立的交互空间。

## 已确认的结论

1. **交互空间独立于需求空间。**
   - 需求空间：User、Story、System、Module、Function
   - 交互空间：InteractionSystem 及其下的交互对象
   - 依赖方向单向：`interaction -> requirement`
   - 交互对象引用需求空间的 System、User、Function、Story；需求空间不反向引用交互空间。

2. **交互对象是接口单位。**
   - UI 应用：页面、对话框、面板、菜单、通知、提示层、流程、组件
   - CLI 工具：命令、交互模式、提问、流程
   - 交互对象不是按钮、输入框、表单、列表、空状态、加载状态等实现细节。

3. **不再用一个共享的 `RequirementInteraction` + `type` 字段。**
   - 每种交互对象使用独立类型，统一命名为 `InteractionXXX`。
   - 公共字段通过内部 `InteractionCommon` 复用，但 Arche 对象类型分开。

4. **删除 `medium = mixed`。**
   - `medium` 只保留 `ui | cli`。
   - 同一产品同时有 UI 和 CLI 时，拆成两个 `RequirementSystem`，各自对应一个 `InteractionSystem`。
   - `mixed` 会掩盖“本该拆系统”的问题，并让交互设计任务和评审标准混在一起。

5. **字段必须满足“有明确用途、智能体知道怎么写”。**
   - 不保留重复字段、派生字段、没有写作标准的“描述”字段。

## InteractionSystem

### 定位

`InteractionSystem` 表示一个“交互系统”，是某个 `RequirementSystem` 在交互空间中的对应物，也是所有交互对象的根。

```text
RequirementSystem 1 ─── 1 InteractionSystem
                              └─ 所有交互对象
```

### qname

```text
interaction/system/<name>
```

`<name>` 必须与对应的需求系统同名：

```text
requirement/system/platform       <-> interaction/system/platform
requirement/system/command-line   <-> interaction/system/command-line
```

### 最终字段

```rust
pub struct InteractionSystem {
    qname: SymbolHash,              // interaction/system/<name>
    name: SymbolHash,               // 与需求系统同名
    requirement_system: SymbolHash, // requirement/system/<name>
    medium: u8,                     // ui | cli
    entries: Vec<SymbolHash>,       // 入口交互对象；只有一个主入口时也写列表
}
```

### 字段说明

#### `name`

- 必填，ASCII kebab-case
- 从需求系统 qname 的本地名复制，不翻译、不改写
- 校验：必须能在需求空间找到同名 `RequirementSystem`

#### `requirement_system`

- 必填，引用 `RequirementSystem`
- 必须和 `name` 对应同一个系统
- 一一对应：每个 RequirementSystem 恰好一个 InteractionSystem；不能有孤儿或重复

#### `medium`

- 必填：`ui | cli`
- 由需求系统的 `app_form` 和实际交互对象决定
- `ui`：只能有 page/dialog/panel/menu/notification/tooltip/flow/component
- `cli`：只能有 command/mode/prompt/flow
- 不保留 `mixed`

#### `entries`

- 入口是“用户不经过本系统的其他交互对象就能直接开始”的交互对象
- 只写 page、flow、command、mode
- 不写 dialog、panel、menu、notification、tooltip、component、prompt
- 每个 entry 必须属于当前 InteractionSystem
- 系统有交互对象时至少一个 entry
- 多个 entry 必须有明确区别：认证状态、首次使用阶段、角色或调用模式
- 如果只是另一个入口之后的导航页面，不是 entry

UI 系统的多入口只在以下情况成立：

- 匿名入口 + 已登录入口
- 首次初始化 + 日常登录
- 找回密码 / 邀请 / 外部链接等独立启动上下文
- 不同角色有独立的直接入口（SSO/直接 URL），且不经过彼此页面

如果所有用户都必须先登录，再由系统跳转到各自首页，那么只有登录页是入口，其他页面是导航目标。

如果 UI 系统允许多个入口，不能只写 `entries: Vec<InteractionXXX>`，需要记录每个入口的启动上下文和用户。建议引入关系对象：

```text
InteractionEntry
  system:      InteractionSystem
  interaction: InteractionPage | InteractionFlow
  context:     anonymous | authenticated | first-run | recovery | role
  users:       [RequirementUser]
  condition:   DocumentText（可选）
```

规则：

- 每个 entry 的 interaction 必须属于当前系统
- context 必须不同
- users 必须不同或有明确区别
- 每个 entry 必须能独立开始
- 不能有两个 entry 的 context + users 完全相同

### 明确不保留的字段

| 字段 | 原因 |
|---|---|
| `display_name` | 与需求系统一一对应，直接使用需求系统的 display_name |
| `description` / `position` | 需求系统已有 position/app_form；再写一段概述没有明确写作标准 |
| `users` | 从需求系统的 users 派生；交互对象自己引用 RequirementUser |
| `functions` | 从需求系统的模块/功能派生；交互对象自己绑定 RequirementFunction |
| `stories` | 属于需求空间；交互对象自己引用 RequirementStory |
| `status` / `version` | 由 Arche 分支、提交、合并请求表达 |
| `interaction_count` | 可从子对象计算，不能存储 |

## 交互对象类型清单

### 根与关系对象

```text
InteractionRoot       交互空间根
InteractionSystem     交互系统，一一对应 RequirementSystem
InteractionUse        宿主对 InteractionComponent 的一次使用/绑定
InteractionEntry      多入口时的一次入口绑定
```

### UI 表面类型

```text
InteractionPage           页面
InteractionDialog         对话框
InteractionPanel          面板/抽屉
InteractionMenu           菜单/浮层
InteractionNotification   通知
InteractionTooltip        提示层
InteractionFlow           流程
InteractionComponent      可复用界面单元
```

### CLI 表面类型

```text
InteractionCommand        命令
InteractionMode           交互模式
InteractionPrompt         提问
InteractionFlow           流程
```

## InteractionComponent 与 InteractionUse

### InteractionComponent

`InteractionComponent` 是参数化的组合交互对象：

- `props`：外部传入的参数
- `slots`：宿主可插入内容的插槽
- `events`：对外事件
- `layout`：内部布局，包含 section、control、child use、slot
- `states`：加载、空、错误、无权限、禁用等
- `functions`：暴露的需求功能
- 可以复用其他 `InteractionComponent`
- 可以打开对话框/菜单/提示/通知，但不能包含页面

### InteractionUse

`InteractionUse` 是对组件的一次使用点/绑定，不是运行时实例，也不复制组件：

```text
InteractionUse
  host:       Page/Dialog/Panel/Menu/Flow/Component
  component:  InteractionComponent
  order:      u32
  props:      参数绑定
  events:     事件绑定
  slots:      插槽绑定
```

规则：

- 宿主和组件必须属于同一个 `InteractionSystem`
- 不能形成循环引用
- 组件改动后，所有 use 共享新结构
- `used_by` 由 use 反向计算，不单独存储
- 每个组件至少被一个宿主使用，或显式标记 standalone

## 对现有设计的影响

1. Arche 新增 `interaction` 根空间。
2. 新增 `InteractionSystem` 与各 `InteractionXxx` 对象类型。
3. `RequirementInteraction` 不再作为功能子对象；`RequirementFunction.interactions` 移除或改反向索引。
4. `RequirementStory` 不再直接挂交互；交互对象引用 Story。
5. `arche check interaction` 新增：
   - 一一对应校验
   - medium 与子对象类型一致
   - entries 规则
   - 跨空间引用
   - 覆盖检查
6. 恢复或新建 `interaction_design` 工作流，按 `InteractionSystem` 拆任务。

## 待继续讨论

1. 各交互对象类型的字段设计：
   - `InteractionPage`
   - `InteractionDialog`
   - `InteractionPanel`
   - `InteractionMenu`
   - `InteractionNotification`
   - `InteractionTooltip`
   - `InteractionFlow`
   - `InteractionCommand`
   - `InteractionMode`
   - `InteractionPrompt`
2. `InteractionComponent` 内部结构：layout/sections/controls/slots 的字段和校验。
3. `InteractionUse` 和 `InteractionEntry` 的字段与关系对象设计。
4. 交互设计工作流的角色、阶段和评审规则。
5. Arche 对象模型、CLI、帮助、校验、树和详情页的实现顺序。
6. 现有需求空间的迁移：当前交互对象数量为 0，确定新空间的初始化和迁移方式。

## 2026-11-28 修正：元素也作为交互对象

讨论后修正：交互设计必须确定 UI 框架，交互操作必须具体到“对哪个控件做什么”。因此：

- 按钮、输入框、下拉框、表格、文本等 UI 元素也是独立的交互对象，统一命名为 `InteractionXxx`。
- 元素对象的操作由 Arche 按类型写死，智能体不定义操作，只设计界面和元素属性。
- `Page` / `Dialog` / `Panel` / `Menu` 等是容器；它们不单独定义操作，页面上可用的操作由放在其中的元素对象决定。
- `InteractionFlow` 的步骤直接引用“元素对象 + 固定操作”，例如“点击取消任务按钮”“在评论输入框输入内容”。
- 与功能无关的交互（hover、focus、scroll 等）不写进交互流程。
- 该条后来被最终简化模型取代：不使用 Section，容器直接存有序子对象列表。
- 元素复用通过 `InteractionComponent`，不把单个按钮做成跨页面共享对象。

待继续确认：

1. Section 内联还是独立对象。
2. 展示元素（Text/Image/Table 等）是否统一提供 `display` 系统操作，还是只作为布局内容。
3. Tooltip/Notification 等没有功能相关操作时是否仍作为交互对象。
4. 元素对象清单及每种类型的固定操作表。

## 2026-11-28 最终简化模型

以下内容取代前面关于 `Page.layout`、Section、LayoutNode、page_modes 的描述。

### 1. 所有视觉容器统一存子对象列表

```text
InteractionPage
InteractionDialog
InteractionPanel
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionComponent
```

每个视觉容器都有：

```rust
pub struct InteractionPage {
    qname: SymbolHash,          // interaction/system/<system>/page/<name>
    name: SymbolHash,
    display_name: String,
    children: Vec<ObjectHash>,  // 有序下级交互对象
}
```

- 没有 `children_count`；`children.len()` 就是数量
- 二进制编码里仍然写长度前缀，这是 `Vec` 的序列化细节
- `children` 的顺序就是界面上的顺序
- Dialog / Panel / Menu / Notification / Tooltip / Component 使用同样的结构

### 2. 下级对象只能是元素或组件使用

允许：

```text
InteractionButton
InteractionLink
InteractionTextInput
InteractionTextarea
InteractionSelect
InteractionCheckbox
InteractionRadioGroup
InteractionSwitch
InteractionDatePicker
InteractionFileUpload
InteractionText
InteractionImage
InteractionBadge
InteractionAvatar
InteractionProgress
InteractionTable
InteractionList
InteractionTree
InteractionDivider
InteractionUse
```

不允许：

```text
InteractionPage
InteractionDialog
InteractionPanel
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionSystem
InteractionFlow
InteractionCommand
InteractionMode
InteractionPrompt
```

Page/Dialog/Panel 等是独立界面，不是容器的子对象。

### 3. 删除的结构

```text
Section
LayoutNode
layout 模式 stack/row/grid/tabs/accordion
page_modes
states
users
route
position
functions
stories
operations
system/parent
```

容器只回答：

> 它叫什么、显示什么标题、按什么顺序包含哪些下级交互对象。

- 权限由需求功能前置条件定义
- 路由由 UI/技术实现负责
- 页面状态由元素条件表达
- 功能、故事、操作由元素和流程派生
- 分组/横排/网格需要时用 `InteractionComponent`，不用 Section

### 4. 元素是独立交互对象

```text
InteractionButton
InteractionTextInput
InteractionSelect
...
```

- 每个元素有自己的 qname、hash、评论
- 每种元素类型由 Arche 固定定义操作，例如 `click`、`input`、`select`
- 智能体只设计界面和元素属性，不定义操作
- 与功能无关的 hover/focus/scroll 不写进交互流程

### 5. InteractionFlow 引用元素操作

每个 `RequirementFunction` 对应一个 `InteractionFlow`：

```text
step:
  actor:       用户
  element:     InteractionButton cancel-task
  operation:   click
  result:      打开取消确认对话框
```

流程只引用：

```text
(element object, 固定 operation)
```

不引用抽象语义操作；语义操作就是 `RequirementFunction`。

### 6. InteractionSystem

```text
InteractionSystem
  name
  requirement_system
  medium: ui | cli
  entries
```

- 与 `RequirementSystem` 一一对应
- `mixed` 已删除
- 入口规则按之前讨论：只有能独立开始的页面/命令/模式才是 entry

### 7. InteractionComponent / InteractionUse

`InteractionComponent` 也是视觉容器：

- 有 `children: Vec<ObjectHash>`
- 有 `props` / `events` / `slots`
- 不包含 Page/Dialog/Panel
- 可以包含元素和其他组件使用

`InteractionUse` 是组件使用点：

```text
InteractionUse
  host
  component
  props 绑定
  events 绑定
  slots 绑定
```

### 8. Object hash 传播

因为容器存的是子对象 hash：

```text
修改子元素
  -> 元素 hash 变化
  -> 容器的 children 变化
  -> 容器 hash 变化
  -> 父容器的 children 变化
```

实现时要处理：

- 子对象修改后更新父 children
- 父 hash 变化后更新祖父
- 删除子对象从父列表移除
- 移动子对象同时更新两个父列表
- children 顺序变化会改变父 hash

### 9. 校验

1. 容器 `children` 非空
2. 每个 hash 都能解析到对象
3. 子对象 parent 必须是当前容器
4. 同一容器内不能重复 hash
5. 子对象类型必须是允许的下级类型
6. 元素和组件使用都必须被父列表引用
7. 没有孤立对象
8. 没有跨容器共享的元素对象；复用走 InteractionComponent
9. `arche check interaction` 检查一一对应、medium、entries、flow 引用、元素固定操作、组件使用

### 10. 待继续

1. 元素类型完整清单
2. 每种元素类型的固定操作表
3. 元素属性字段（label/binding/options/columns 等）
4. InteractionComponent 的 props/events/slots 字段
5. InteractionUse 的绑定字段
6. InteractionFlow 的 step 字段和错误分支
7. interaction_design 工作流
8. Arche 对象模型、CLI、帮助、校验、树、详情页的实现顺序

## 2026-11-28 定稿：交互对象字段设计原则

交互设计是文档，不是运行时契约。程序员导出文档阅读；Arche 只存对象、校验结构，不执行行为、不解析表达式。

### 1. 容器

```text
InteractionPage
InteractionDialog
InteractionPanel
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionComponent
```

字段：

```text
name
display_name
children: Vec<ObjectHash>
```

没有：

```text
layout
Section
states
page_modes
users
route
position
functions
stories
operations
action
target
```

容器只回答：它叫什么、显示什么标题、按什么顺序包含哪些下级交互对象。

### 2. 元素

每个元素是独立 Arche 对象，有自己的 qname、hash、评论。

字段：

```text
name
<元素内容字段>
position    String，一句话说明
notes       Vec<String>，附加说明
```

没有：

```text
style
description
action
target
operation
visible_when
enabled_when
busy_when
表达式
脚本
```

`position` 是一句话摘要；`notes` 写什么时候显示/隐藏/禁用、边界情况等，是给人看的说明，不是可执行条件。

### 3. Button

```rust
pub struct InteractionButton {
    qname,
    name,
    text,
    position,
    notes: Vec<String>,
}
```

例子：

```text
Button cancel-task
  name:     cancel-task
  text:     取消任务
  position: 打开取消确认对话框。
  notes:
    - 当前用户没有取消权限时隐藏。
    - 任务已完成或已取消时不显示。
```

### 4. 行为

行为只写在 `InteractionFlow`。

```text
InteractionFlow
  function
  description
  steps:
    - actor
      element
      action
      result
      branch
```

- `position` / `notes` 是摘要和补充
- `InteractionFlow` 是详细事实
- 两者矛盾时以 Flow 为准
- 每个 Button 必须被至少一个 InteractionFlow 引用
- 没有被 Flow 引用的 Button 是未定义按钮，校验报错

### 5. 校验

`arche check interaction` 只校验结构和引用：

1. qname、parent、children 合法
2. 子对象类型合法
3. 引用存在
4. 容器 children 非空、无重复
5. Button 必须被 Flow 引用
6. 不执行行为
7. 不解析表达式
8. 不检查运行时状态

### 6. 设计原则

1. 文档优先：交互设计产出的是文档，不是代码
2. 结构、内容、说明分离
3. 容器与元素分层
4. 每个元素类型独立设计字段，不用共享字段 struct
5. 行为只在 InteractionFlow
6. 不写可执行语义
7. 不写表达式、脚本、条件 DSL
8. 不在元素和流程里重复描述
9. 引用必须可校验
10. 字段最小化：没有明确用途的字段不加

## 2026-11-28 修正：去掉 InteractionComponent 和 InteractionUse

- 删除 `InteractionComponent`。
- 删除 `InteractionUse`，因为它只用于引用组件。
- 所有视觉容器的 `children` 只能包含元素对象。
- 不再有组件复用；相同内容在各自容器里分别建模。
- 交互对象类型从 44 种减少到 42 种。
- 用户能面对的交互对象从 39 种减少到 38 种。

## 2026-11-28 修正：去掉 InteractionEntry

- 删除 `InteractionEntry` 对象类型。
- `InteractionSystem.entries` 改为 `Vec<ObjectHash>`。
- `entries` 只引用入口交互对象：UI 用 Page，CLI 用 Command 或 Mode。
- 不存入口 context/description/users。
- 交互对象类型从 42 种减少到 41 种。
- 用户能面对的交互对象仍是 38 种。

## 2026-11-28 修正：UI 元素统一为 InteractionElement

- 删除 29 个独立 UI 元素对象类型。
- 统一为一个 Arche 对象类型：`InteractionElement`。
- `kind` 区分元素类型。
- 元素字段：`name`、`kind`、`position`、`notes: Vec<String>`、`properties`。
- `properties` 是按 kind 定义键值对；具体键由 kind 的 schema 校验。
- 容器 `children` 只能包含 `InteractionElement`。
- Arche 对象类型从 41 种减少到 13 种。
- 元素 kind 仍然是 29 种。

## 2026-11-28 定稿：InteractionElement 与元素字段

本节取代前面关于独立 UI 元素类型、`InteractionComponent`、`InteractionUse`、
`InteractionEntry`、Section、LayoutNode 的描述。冲突时以本节为准。

### 1. 最终对象清单

```text
根与关系：
  InteractionRoot
  InteractionSystem

视觉容器（6）：
  InteractionPage
  InteractionDialog
  InteractionPanel
  InteractionMenu
  InteractionNotification
  InteractionTooltip

CLI 表面（3）：
  InteractionCommand
  InteractionMode
  InteractionPrompt

元素（1 个 Arche 对象类型，29 种 kind）：
  InteractionElement

流程（1）：
  InteractionFlow
```

- Arche 对象类型：13 种
- 用户可感知的交互对象 kind：38 种（6 个视觉容器 + 3 个 CLI 表面 + 29 种元素）

### 2. InteractionElement 公共字段

```rust
pub struct InteractionElement {
    qname: SymbolHash,
    name: SymbolHash,
    kind: ElementKind,          // 29 种之一，kebab-case
    position: String,           // 一句话说明元素作用
    notes: Vec<String>,         // 特殊状态、替代文本、回退、边界说明
    properties: ElementProperties, // 按 kind 定义字段，键为 snake_case
}
```

规则：

- `kind` 必须是 29 种元素类型之一。
- `properties` 的键必须与该 kind 的 schema 完全匹配；不能出现未定义字段。
- `position` 必填且非空。
- `notes` 可选；每条非空。
- 元素没有 `children`，不能包含其他交互对象。
- 元素没有 `action`、`target`、`operation`、`source`、`alt` 字段。

### 3. 29 种 kind 的专属字段

`?` 表示可选。不填表示默认值、无约束或不适用，含义见第 5 节。

| kind | 专属字段 |
|---|---|
| `button` | `text` |
| `link` | `text` |
| `text` | `content` |
| `image` | 无 |
| `badge` | `text` |
| `avatar` | 无 |
| `progress` | `label?`, `value_description` |
| `chart` | `chart_type`, `data_description`, `axes_description?` |
| `divider` | `orientation?` |
| `text-input` | `label`, `placeholder?`, `required?`, `default?`, `validation?` |
| `number-input` | `label`, `placeholder?`, `required?`, `default?`, `min?`, `max?`, `step?`, `validation?` |
| `password-input` | `label`, `placeholder?`, `required?`, `validation?` |
| `textarea` | `label`, `placeholder?`, `required?`, `default?`, `rows?`, `validation?` |
| `select` | `label`, `options_description`, `multiple?`, `required?`, `default?`, `placeholder?` |
| `combobox` | `label`, `options_description`, `multiple?`, `required?`, `default?`, `placeholder?` |
| `checkbox` | `label`, `default?`, `required?` |
| `radio-group` | `label`, `options_description`, `required?`, `default?` |
| `switch` | `label`, `default?` |
| `date-picker` | `label`, `placeholder?`, `format`, `required?`, `validation?` |
| `date-range-picker` | `label`, `format`, `required?`, `validation?` |
| `time-picker` | `label`, `placeholder?`, `format`, `required?`, `validation?` |
| `slider` | `label`, `min`, `max`, `step?`, `default?` |
| `file-upload` | `label`, `accept?`, `max_size?`, `multiple?`, `required?` |
| `rich-text-editor` | `label`, `placeholder?`, `required?`, `toolbar?`, `validation?` |
| `code-editor` | `label`, `language?`, `required?`, `validation?` |
| `table` | `columns`, `data_description`, `selection?` |
| `list` | `data_description`, `item_description`, `selection?` |
| `tree` | `data_description`, `node_description`, `selection?` |
| `pagination` | `page_size` |

### 4. 字段语义

文案类：

| 字段 | 用途 | 设计阶段写法 |
|---|---|---|
| `text` | 按钮、链接、标记上的可见文字 | 固定文案，或明确的文案模板 |
| `label` | 字段或控件的标签 | 固定文案 |
| `content` | 静态文本内容 | 固定文案，或明确的文案模板 |
| `placeholder` | 空值时的输入提示 | 固定文案 |
| `options_description` | 选项是什么 | 固定选项列表，或数据来源说明；不写运行时选项数组 |
| `columns` | 表格列名和顺序 | 列名列表；不写单元格数据 |
| `toolbar` | 富文本允许的格式能力 | 例如 `bold`、`italic`、`link`、`list` |
| `validation` | 校验规则和错误提示 | 长度、格式、范围、必填组合等；不写表达式 |
| `format` | 日期/时间的显示格式 | 例如 `YYYY-MM-DD`、`HH:mm` |

约束类：

| 字段 | 用途 | 设计阶段写法 |
|---|---|---|
| `required` | 是否必填 | 布尔值；不填默认 false |
| `default` | 固定默认值 | 只写设计决定的固定值；数据相关默认值不写 |
| `min` / `max` | 数值范围 | 设计约束 |
| `step` | 数值步长 | 设计约束；不填默认 1 |
| `multiple` | 是否允许多选/多文件 | 布尔值；不填默认 false |
| `selection` | 表格/列表/树的选择方式 | `none`、`single`、`multiple`；不填默认 `none` |
| `accept` | 允许上传的文件类型 | MIME 类型或扩展名 |
| `max_size` | 单个文件大小上限 | 设计约束 |
| `rows` | 文本域可见行数 | 整数；不填默认 3 |
| `page_size` | 每页条数 | 整数 |
| `orientation` | 分割线方向 | `horizontal` 或 `vertical`；不填默认 `horizontal` |

描述类：

| 字段 | 用途 | 设计阶段写法 |
|---|---|---|
| `chart_type` | 图表类型 | `line`、`bar`、`pie`、`area`、`scatter` |
| `language` | 代码编辑器的语言 | 例如 `rust`、`typescript`；不指定时由编辑器自动判断 |
| `data_description` | 展示什么数据 | 说明数据含义和范围；不写查询、API 或实际数据 |
| `axes_description` | 坐标轴含义 | 横轴/纵轴分别表示什么；无坐标轴时省略 |
| `value_description` | 进度值的含义和范围 | 例如“已完成任务数 / 总任务数，0-100%” |
| `item_description` | 列表每一项显示什么 | 说明每项的组成；不写具体数据 |
| `node_description` | 树节点显示什么 | 说明每个节点的组成；不写具体数据 |

### 5. 可选字段的缺省含义

| 字段 | 不填的含义 |
|---|---|
| `required?` | 非必填 |
| `multiple?` | 单选/单文件 |
| `selection?` | 不可选择（`none`） |
| `orientation?` | 水平 |
| `rows?` | 3 行 |
| `step?` | 1 |
| `placeholder?` | 不显示占位提示 |
| `default?` | 无设计默认值 |
| `validation?` | 无额外校验 |
| `min?` / `max?` | 不限制 |
| `accept?` | 不限文件类型 |
| `max_size?` | 不限文件大小 |
| `toolbar?` | 使用编辑器默认工具栏 |
| `language?` | 不指定语言 |
| `axes_description?` | 不单独说明坐标轴 |
| `label?`（`progress`） | 不显示标签 |
| `notes` | 无附加说明 |

### 6. 删除和移出的字段

| 字段 | 处理 |
|---|---|
| `source`（Image/Avatar） | 删除；URL 或图片数据在设计阶段不可知 |
| `alt` / `alt_spec` | 删除；替代文本写入 `notes` |
| `options` 实际选项数组 | 删除；用 `options_description` |
| 具体日期 `min` / `max` | 删除；用 `validation` 说明允许范围 |
| `default` 日期/时间 | 删除；用 `notes` 写“默认今天”等规则 |
| `max_length` / `pattern` | 合并进 `validation` |
| `searchable`（Combobox） | 删除；Combobox 本身可搜索 |
| `style` / `color` / `size` / `icon` | 删除；属于视觉设计 |
| `action` / `target` / `operation` | 删除；行为只写在 `InteractionFlow` |
| `visible_when` / `enabled_when` / `busy_when` | 删除；特殊状态写 `notes` 或 Flow |
| `children` | 删除；元素不能包含下级对象 |
| `tone`（Badge） | 删除；状态由文字或 `notes` 表达 |

### 7. 特殊 kind

#### Image / Avatar

没有专属字段，只靠 `kind`、`position`、`notes` 表达：

```text
kind: image
position: 显示项目封面图。
notes:
  - 替代文本：项目封面：{project.name}。
  - 没有封面时显示默认图。
```

```text
kind: avatar
position: 显示成员头像。
notes:
  - 替代文本：成员头像：{user.display_name}。
  - 没有头像时显示姓名首字母。
```

#### Select / Combobox / RadioGroup

不写运行时选项数组，只写选项说明：

```text
kind: select
label: 执行者
options_description: 当前项目中承担执行角色的成员。
required: true
```

固定选项可以写在说明里：

```text
options_description: core / primary / secondary / peripheral。
```

#### Date / Time

不写具体日期范围或默认日期：

```text
kind: date-picker
label: 截止日期
format: YYYY-MM-DD
required: true
validation: 只能选择今天或之后的日期。
notes:
  - 默认选择今天。
```

#### Table / List / Tree

只写设计结构和数据说明，不写数据行：

```text
kind: table
columns:
  - 任务
  - 状态
  - 执行者
data_description: 当前项目的任务列表。
selection: single
```

```text
kind: list
data_description: 当前任务的评论。
item_description: 每条显示评论人、时间和正文。
selection: none
```

```text
kind: tree
data_description: 项目需求的层级结构。
node_description: 每个节点显示需求名称和类型。
selection: single
```

#### Progress / Chart

不写实际值或数据点：

```text
kind: progress
label: 完成度
value_description: 已完成任务数 / 总任务数，范围 0-100%。
```

```text
kind: chart
chart_type: line
data_description: 每周发布次数。
axes_description: 横轴是周，纵轴是发布次数。
```

#### Divider / Pagination

```text
kind: divider
orientation: vertical
```

```text
kind: pagination
page_size: 20
```

### 8. InteractionFlow

行为只写在 `InteractionFlow`：

```text
InteractionFlow
  function
  description
  steps:
    actor
    element
    action
    result
    branch
```

- `element` 引用一个 `InteractionElement`。
- `action` 是自然语言描述的操作，例如“点击”“输入”“选择”；它不是元素上的字段，也不是可执行操作。
- `result` 描述操作后的可观察结果。
- `branch` 描述失败、取消、拒绝、权限不足等分支。
- `position` / `notes` 是摘要和补充；与 Flow 矛盾时以 Flow 为准。
- 每个 Button 和 Link 必须被至少一个 Flow 引用；未被引用的 Button/Link 是未定义交互，校验报错。
- 不写 hover、focus、scroll 等与功能无关的交互。

### 9. 校验

`arche check interaction` 对元素做以下校验：

1. `kind` 必须是 29 种之一。
2. `properties` 的键必须与该 kind 的 schema 一致；未定义字段报错。
3. 必填字段必须存在且非空。
4. 不允许 `source`、URL、API、查询语句或实际数据值。
5. 不允许把 `alt` 作为字段；替代文本必须在 `notes`。
6. 不允许实际动态选项数组；只能写 `options_description`。
7. 不允许具体日期范围字段；只能写 `validation` 或 `notes`。
8. `position` 非空；`notes` 中每条非空。
9. Button 和 Link 必须被至少一个 `InteractionFlow` 引用。
10. 不允许表达式、脚本、代码或条件 DSL。
11. 元素上不允许 `action`、`target`、`operation`、`visible_when`、`enabled_when`、`busy_when`。
12. 可选字段不填时，按第 5 节解释；校验不要求补默认值。
13. `qname`、父容器、`children` 合法；元素只能出现在视觉容器中。
14. 不允许孤立元素；每个元素必须被某个容器引用。
15. 不允许循环引用。

### 10. 容器字段状态

已确认：

```text
InteractionPage
InteractionPanel
  name
  display_name
  position
  notes: Vec<String>
  children: Vec<ObjectHash>
```

`position` 说明这个页面/面板的用途；`notes` 写特殊状态或边界说明。
前面“容器没有 position”的描述已被本节取代。

待逐一确认：

```text
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
```

这些容器是否和 Page/Panel 一样需要 `position` / `notes`，在后续对象讨论中确定。

### 11. 待继续

1. `InteractionDialog` 字段。
2. `InteractionMenu` 字段。
3. `InteractionNotification` 字段。
4. `InteractionTooltip` 字段。
5. `InteractionCommand` 字段。
6. `InteractionMode` 字段。
7. `InteractionPrompt` 字段。
8. `InteractionFlow` 的完整 step 字段和校验。
9. `InteractionRoot` 的字段和初始化方式。
10. Arche 对象模型、codec、CLI、帮助、`arche check interaction`、树和详情页的实现顺序。
11. `interaction_design` 工作流的角色、阶段和评审规则。
12. 现有需求空间的迁移；当前交互对象数量为 0，需要确定初始化方式。

## 2026-11-28 盘点：容器、CLI 对象、Flow 与 Root

本节继续盘点 `InteractionElement` 之外的对象。标“待确认”的项尚未定稿。

### 1. 视觉容器

| 对象 | `display_name` | `position` | `notes` | `children` | 专属字段 |
|---|---|---|---|---|---|
| `InteractionPage` | 必填 | 必填 | 可选 | 元素，有序 | 无 |
| `InteractionPanel` | 必填 | 必填 | 可选 | 元素，有序 | 无 |
| `InteractionDialog` | 必填 | 必填 | 可选 | 元素，有序 | 无 |
| `InteractionMenu` | 无 | 必填 | 可选 | 元素，有序 | 无 |
| `InteractionNotification` | 无 | 必填 | 可选 | 元素，有序 | `level` |
| `InteractionTooltip` | 无 | 必填 | 可选 | 元素，有序 | `anchor` |

#### `display_name` 只给有标题栏的表面（建议）

- Page、Panel、Dialog 有独立的标题栏，`display_name` 是标题。
- Menu、Notification、Tooltip 的标题或正文属于内容，用 `text` 元素表达，不设 `display_name`。
- 这样避免同一标题既写 `display_name` 又写 `text` 子元素。

#### Dialog

```rust
pub struct InteractionDialog {
    qname,
    name,
    display_name,
    position,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement
}
```

- 不设 `modal` 字段。模态/非模态、是否可点遮罩关闭、是否可按 Esc 关闭，写在 `notes` 或 `InteractionFlow`。
- 不设 `trigger`。由 Flow 描述从哪个元素、什么操作打开。
- 不设 `size`、`placement`、`route`。

#### Menu

```rust
pub struct InteractionMenu {
    qname,
    name,
    position,
    notes: Vec<String>,
    host: ObjectHash,          // InteractionSystemEntry | Page | Panel | Dialog
    children: Vec<ObjectHash>, // InteractionElement
}
```

- `host` 必填，说明菜单出现在哪个界面。
- 菜单本身的标题或分组标题用 `text` 子元素。
- 触发菜单的按钮文字属于触发元素，不属于菜单。
- 不设 `anchor`。菜单由 Flow 中的触发步骤定位；上下文菜单的触发方式也写在 Flow。
- 不设 `selection`、`multiple`、`placement`。

#### Notification

```rust
pub struct InteractionNotification {
    qname,
    name,
    position,
    notes: Vec<String>,
    host: ObjectHash,          // InteractionSystemEntry | Page | Panel | Dialog
    level: NotificationLevel,  // info | success | warning | error
    children: Vec<ObjectHash>, // InteractionElement
}
```

- `host` 必填，说明通知出现在哪个界面；不能省略。
- `level` 必填，表示语义级别，不只是颜色。中立通知用 `info`。
- 标题和正文用 `text` 子元素，不用 `display_name`。
- 不设 `duration`、`dismissible`、`placement`、`channel`；这些写在 `notes` 或 Flow。
- 通用通知容器应拆成具体通知对象；不要在运行时决定 `level`。

#### Tooltip

```rust
pub struct InteractionTooltip {
    qname,
    name,
    position,
    notes: Vec<String>,
    anchor: ObjectHash,        // InteractionElement，被提示的元素
    children: Vec<ObjectHash>, // InteractionElement
}
```

- `anchor` 必填，指向这个提示所解释的元素。
- Tooltip 的触发是 hover/focus，按现有规则不写进 Flow，因此 `anchor` 是唯一的结构化关联。
- `anchor` 必须是同一 `InteractionSystem` 中的 `InteractionElement`；不能是 Page/Panel 等表面。
- 不设 `placement`、`delay`、`interactive`；布局和行为写 `notes`。
- 不设 `display_name`；提示文字用 `text` 子元素。

#### 容器共同规则

- `children` 只能包含 `InteractionElement`，有序，非空，无重复。
- 元素不能包含下级对象。
- 容器不设 `layout`、`states`、`page_modes`、`users`、`route`、`functions`、`stories`、`operations`、`action`、`target`。
- 权限来自需求功能的前置条件；路由和视觉布局由实现负责。

### 2. CLI 表面

#### InteractionCommand

```rust
pub struct InteractionCommand {
    qname,
    name: SymbolHash,        // 对象名，kebab-case
    invocation: String,      // 用户实际输入的命令路径，例如 "task start"
    position: String,        // 一句话说明命令做什么
    parameters: Vec<CommandParameter>, // 内联结构，不是独立 Arche 对象
    notes: Vec<String>,
}

pub struct CommandParameter {
    name: String,            // "task-id" 或 "-f, --force"
    kind: ParameterKind,     // argument | option
    description: String,
    required: bool,
    value_name: Option<String>, // option 专用；None 表示 flag
    default: Option<String>,
    multiple: Option<bool>,  // 不填默认 false
}
```

字段规则：

- `invocation` 不含程序名，只写命令路径，例如 `task start`，不写 `foundry task start`。
- `parameters` 的顺序就是 usage 中的顺序；位置参数在前，选项在后。
- `CommandParameter.name`：
  - 位置参数写值名，例如 `task-id`。
  - 选项写 `--force`，有短名时写 `-f, --force`。
- `value_name`：
  - 选项带值时写值名，例如 `project`，渲染为 `--project <project>`。
  - 选项不带值时省略，表示 flag。
  - 位置参数必须省略；它的 `name` 就是值名。
- `required` 必填。
- `default` 只允许出现在非必填参数上；必填参数不能有默认值。
- `multiple` 不填为 false；位置参数表示可变参数，选项表示可重复。
- flag 不能有 `value_name`、`default`；`multiple` 只用于可重复选项。

不设：

```text
display_name
usage
output
exit_codes
aliases
examples
subcommands
```

- `usage` 由 `invocation + parameters` 渲染，不存储。
- 别名、示例、输出格式、退出码写在 `notes`。
- 子命令用完整 `invocation` 表达，例如 `issue list`、`issue get`，不建命令层级。
- 全局选项暂时没有归属，见第 5 节。

#### InteractionMode

```rust
pub struct InteractionMode {
    qname,
    name,
    position,
    prompt: String,                 // 等待输入时显示的提示，例如 "foundry> "
    commands: Vec<ObjectHash>,      // 本模式可用的 InteractionCommand
    notes: Vec<String>,
}
```

- 模式是持续等待输入的交互表面，不是一次性命令。
- `prompt` 必填；写固定提示或明确的提示模板。
- `commands` 是本模式可用的命令关系，不是所有权；命令仍直接属于 `InteractionSystem`。
- `commands` 可以为空，表示接受自由输入；此时 `notes` 必须说明输入规则。
- 被引用的命令必须属于同一系统，不能重复。
- 不设 `display_name`、`exit`、`children`、`prompts`；退出方式和提问由 Flow 描述。

#### InteractionPrompt

```rust
pub struct InteractionPrompt {
    qname,
    name,
    text: String,             // 显示给用户的问题
    position: String,         // 这个回答控制什么
    host: ObjectHash,         // InteractionCommand | InteractionMode
    input: PromptInput,       // confirm | text | number | select | secret
    options: Vec<String>,     // select 专用；每项 "值：说明"
    default: Option<String>,
    multiple: Option<bool>,   // select 专用；不填默认 false
    validation: Option<String>,
    notes: Vec<String>,
}
```

- `host` 必填，说明这个提问属于哪个命令或模式。
- `input` 必填，决定如何接收和解析回答。
- `options` 只在 `select` 时非空；其他类型必须为空。
- `options` 的每一项写 `值：说明`，例如 `yes：覆盖`、`no：保留`。
- `default` 可选；`confirm` 写 `yes` 或 `no`，`select` 必须是 `options` 中的值。
- `multiple` 只用于 `select`；不填默认 false。
- `validation` 只用于 `text`、`number`、`secret`；写约束和错误提示，不写表达式。
- 不设 `required`；提示本身会等待回答，有 `default` 时可直接回车。
- 不设 `display_name`、`placeholder`、`children`。

### 3. InteractionFlow

```rust
pub struct InteractionFlow {
    qname,
    name,
    function: SymbolHash,     // RequirementFunction qname
    position: String,         // 一句话说明这个流程覆盖什么
    steps: Vec<FlowStep>,
}

pub struct FlowStep {
    actor: String,                  // 用户角色或“系统”
    interaction: Option<ObjectHash>, // 被操作的交互对象；系统步骤可为空
    action: String,                 // 自然语言操作，例如“点击”“输入”“回答”
    result: String,                 // 可观察结果
    branch: Option<String>,         // 失败、取消、拒绝、冲突等分支
}
```

规则：

- 当前建议一个 `RequirementFunction` 对应一个 `InteractionFlow`。
- `function` 必填，必须存在，并且属于当前系统对应的需求系统。
- `position` 取代原来的 `description`，写一句话摘要。
- `steps` 非空、有序。
- 用户步骤必须引用一个 `interaction`；系统步骤可以为空，但 `action` 必须说明系统做什么。
- `interaction` 可以是：
  - UI：Page、Dialog、Panel、Menu、Notification、Tooltip、Element。
  - CLI：Command、Mode、Prompt。
- `interaction` 必须属于同一 `InteractionSystem`，且类型与 `medium` 一致。
- `action` 和 `result` 必填且非空。
- `branch` 可选；一个字符串可以写多个分支，按“条件 -> 结果”写。
- 不设 `element`（改名为 `interaction`，因为 CLI 流程也要用）。
- 不设 `target`、`operation`、`condition`、`next`、表达式。

### 4. InteractionSystem 与 InteractionRoot

#### InteractionSystem

```rust
pub struct InteractionSystem {
    qname,
    name,
    requirement_system,
    medium,                   // ui | cli
    objects: Vec<ObjectHash>, // 所有直属成员：表面 + Flow
    entries: Vec<ObjectHash>, // objects 的子集：Page | Command | Mode
}
```

- `objects` 是 `InteractionSystem` 的字段，不是 `InteractionPage` 的字段；Page 只有 `children`。
- `objects` 列出所有直属成员：Page、Panel、Dialog、Menu、Notification、Tooltip、Command、Mode、Prompt、Flow。
- `objects` 不包含 `InteractionElement`；元素是容器的 `children`。
- `objects` 不包含 `InteractionSystem` 自己。
- `objects` 无顺序含义；只表达归属和成员集合。
- `entries` 必须是 `objects` 的子集，且只能引用 Page、Command、Mode。
- 前面的“entries 可以引用 Flow”已废弃；Flow 不是用户直接启动的表面。
- 只有 `entries` 中的对象能独立开始；其他表面必须由 Flow 或 Mode 的 `commands` 引用。

为什么需要 `objects`：

- 只有 `entries` 时，Dialog、Menu、Notification、Tooltip、Prompt、Flow 等非入口对象无法枚举。
- 无法校验孤立对象、重复成员和 medium 不一致。
- 用 parent qname 扫描也能实现，但显式成员集合更直接，和容器 `children` 的模型一致。

#### InteractionRoot

```rust
pub struct InteractionRoot {
    qname,
    name,
    parent: SymbolHash,       // Root qname
    systems: Vec<ObjectHash>, // InteractionSystem
}
```

- 一个仓库一个 `InteractionRoot`。
- `systems` 无重复，每个 `InteractionSystem` 的 parent 是根。
- 每个 `RequirementSystem` 恰好对应一个 `InteractionSystem`；不能有孤儿或重复。
- 不设 `display_name`、`position`、`objects`、`flows`。

### 5. 本轮发现的结构缺口

1. **系统成员枚举**
   - 只有 `entries` 无法枚举非入口对象。
   - 建议：`InteractionSystem.objects`，`entries` 作为子集。

2. **Tooltip 的关联**
   - Tooltip 由 hover/focus 触发，现有规则不写进 Flow。
   - 没有 `anchor` 时，无法知道提示属于哪个元素。
   - 建议：`anchor: ObjectHash` 必填。

3. **Flow 的引用类型**
   - 原字段 `element` 只适用于 UI，CLI 流程无法引用 Command/Mode/Prompt。
   - 建议：改名为 `interaction`，允许 UI 和 CLI 对象。

4. **CLI 全局选项**
   - `--project`、`--token` 这类全局选项不属于单个命令，也不属于单个 Mode。
   - 当前没有字段承载。
   - 待确认：在 `InteractionSystem` 增加 `global_parameters: Vec<CommandParameter>`，还是写进系统级 `notes`。

5. **命令子命令**
   - 当前用完整 `invocation` 表达 `issue list`，不建命令层级。
   - 待确认：是否需要 `subcommands` 字段；如果需要，`InteractionCommand` 会变成容器。

6. **Panel 的定位**
   - 当前模型把 Panel 当作独立表面，不是 Page 的子容器。
   - 如果 Panel 要替代 Section，就必须允许 Page 的 `children` 包含 Panel；这会改变“children 只能是元素”的规则。
   - 待确认：Panel 是独立抽屉/侧栏，还是页面内分组容器。

7. **Dialog 的模态**
   - 当前不设 `modal` 字段，写在 `notes` 或 Flow。
   - 待确认：模态是否是必须结构化的设计决策。

8. **Notification 的 level**
   - 当前设为必填字段。
   - 待确认：level 是否只是视觉样式；如果是，应移入 `notes`。

9. **Mode.commands**
   - 当前作为“可用命令”关系，不是所有权。
   - 待确认：模式可用命令是否应由 Flow 表达，而不是字段。

10. **Flow 与 Function 的一一对应**
    - 当前要求一个功能一个 Flow。
    - 待确认：纯系统功能是否也需要 Flow；一个功能是否需要多个 Flow（正常/异常分开）。

### 6. 待确认清单

1. `InteractionSystem.objects` 是否加入。
2. CLI 全局选项放在哪里。
3. 是否需要命令子命令层级。
4. Panel 是独立表面还是 Page 子容器。
5. Dialog 是否需要 `modal` 字段。
6. Notification 的 `level` 是否保留为字段。
7. Mode 的 `commands` 是否保留。
8. Flow 是否严格一功能一流程。
9. Tooltip 的 `anchor` 是否必填。
10. Flow 的 `element` 改名 `interaction` 是否接受。
11. `display_name` 是否只给 Page/Panel/Dialog。

## 2026-11-28 修正：承载界面与 InteractionSystemEntry

本节取代上一节的 `InteractionSystem.objects` 平铺模型。UI 对象不能都直接挂在
`InteractionSystem` 下；除了系统顶层界面，其他 UI 对象必须有承载界面。

### 1. Panel 是带标题的容器组

```rust
pub struct InteractionPanel {
    qname,
    name,
    display_name: String,      // 组标题，必填
    position: String,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- Panel 是 Page/Dialog 内的带标题容器组，不是独立顶层表面。
- 宿主是 Page、Dialog 或另一个 Panel；Page/Dialog 的 `children` 允许
  `InteractionElement | InteractionPanel`。
- Panel 的 `children` 允许 `InteractionElement` 和 `InteractionPanel`，即可以嵌套。
- 嵌套 Panel 仍必须有 `display_name` 标题，不能省略。
- 嵌套层级不设上限，但不能形成循环。
- Panel 不单独设 `host` 字段；parent/children 表达宿主。
- 如果以后需要抽屉或浮层 Panel，再单独讨论；当前 Panel 是内容容器。

### 2. InteractionSystemEntry

```rust
pub struct InteractionSystemEntry {
    qname,
    name,
    description: String,        // 用行业标准术语说明这个入口是什么
    children: Vec<ObjectHash>,  // Element | Dialog | Menu | Notification | Tooltip
}
```

定位：

- 表示操作系统级 UI 入口或宿主。
- 挂在 `InteractionSystem` 下，是系统顶层对象。
- 只有涉及系统级 UI 入口时才创建；没有就不创建。
- `description` 必填，用文字说明入口是什么，必须用行业标准术语。

`description` 示例：

```text
桌面（desktop）
Windows 系统托盘（system tray），也称通知区域（notification area）
macOS 菜单栏（menu bar）
macOS 程序坞（Dock）
macOS 通知中心（Notification Center）
Android 通知面板（notification shade）
Android 主屏幕（Home screen）
iOS 主屏幕（Home screen）
iOS 通知中心（Notification Center）
Linux 系统托盘（system tray）
Linux 桌面环境面板（panel）
浏览器标签页（browser tab）
浏览器书签栏（bookmark bar）
浏览器扩展弹窗（extension popup）
```

Android 术语：

- “通知流”不是标准说法。
- 标准说法是“通知面板（notification shade）”，中文也常说“通知栏”；
  “notification drawer” 是“通知抽屉”。
- 通知列表本身叫“通知列表（notification list）”，它位于通知面板内。
- 对象描述应写：`Android 通知面板（notification shade）`。

`children` 允许：

```text
InteractionElement       桌面图标、托盘图标、通知内容元素
InteractionDialog        桌面/托盘对话框
InteractionMenu          托盘菜单、桌面右键菜单
InteractionNotification  系统通知
InteractionTooltip       托盘图标提示
```

`children` 不允许：

```text
InteractionPage
InteractionSystemEntry
InteractionFlow
InteractionSystem
InteractionRoot
```

规则：

- `children` 非空。
- 不设 `display_name`、`position`、`notes`；`description` 足够。
- 入口本身不设 `host`；parent 是 `InteractionSystem`。
- Dialog 一般挂在桌面（`desktop`）这个 `InteractionSystemEntry` 下。

示例：

```text
InteractionSystemEntry windows-system-tray
  description: Windows 系统托盘（system tray），也称通知区域（notification area）。
  children:
    - Element tray-icon
    - Menu tray-menu
    - Notification update-available
```

```text
InteractionSystemEntry android-notification-shade
  description: Android 通知面板（notification shade），用户下拉状态栏后看到通知列表。
  children:
    - Notification task-completed
```

```text
InteractionSystemEntry desktop
  description: 桌面（desktop）。
  children:
    - Element desktop-icon
    - Dialog settings
```

### 3. 承载关系表

| 对象 | 承载界面 | 说明 |
|---|---|---|
| `InteractionPage` | `InteractionSystem` | 系统顶层页面；entry point 或导航目标 |
| `InteractionPanel` | Page / Dialog / Panel | 带标题容器组；进入宿主的 `children`，可嵌套 |
| `InteractionMenu` | `InteractionSystemEntry` / Page / Panel / Dialog | 浮层；必须有宿主 |
| `InteractionNotification` | `InteractionSystemEntry` / Page / Panel / Dialog | 必须有宿主；不能是系统级独立对象 |
| `InteractionTooltip` | `anchor` 元素所在的容器 | `anchor` 必填；宿主由 anchor 推导 |
| `InteractionDialog` | `InteractionSystemEntry` / Page / Panel | 桌面场景一般挂桌面入口 |
| `InteractionCommand` | `InteractionSystem` / `InteractionMode` | 顶层命令或模式内命令 |
| `InteractionMode` | `InteractionSystem` | CLI 会话 |
| `InteractionPrompt` | `InteractionCommand` / `InteractionMode` | CLI 提问 |
| `InteractionElement` | Page / Panel / Dialog / Menu / Notification / Tooltip / `InteractionSystemEntry` | 容器的 `children` |
| `InteractionFlow` | `InteractionSystem` | 无 UI 宿主；跨界面行为文档 |
| `InteractionSystemEntry` | `InteractionSystem` | 系统级 UI 入口 |
| `InteractionSystem` | `InteractionRoot` | 系统级 |
| `InteractionRoot` | 无 | 根 |

### 3.1 `anchor` 的用途

`host` 和 `anchor` 解决两个不同问题：

- `host`：这个对象属于哪个界面，回答“在哪个页面/面板/系统入口里”。
- `anchor`：这个覆盖层贴在哪个元素上，回答“相对哪个元素出现”。

`anchor` 是设计期的引用，不是运行时动作，也不是触发器。

当前只让 Tooltip 必填 `anchor`：

- Tooltip 的触发是 hover/focus，按现有规则不写进 Flow。
- 没有 `anchor` 时，不知道提示解释哪个元素。
- 所以 `Tooltip.anchor` 必填，指向一个 `InteractionElement`。
- Tooltip 的宿主由 `anchor` 元素所在的容器推导，不单独写 `host`。

Menu 不用 `anchor`：

- 菜单的触发（点击、右键）写在 Flow。
- `host` 已经说明在哪个页面/面板/系统入口。
- 具体贴着哪个元素由 Flow 的触发步骤描述。
- 如果以后发现定位不够，再加可选 `anchor`。

Notification 不用 `anchor`：

- 页面级通知只需要 `host`。
- 内联通知如果需要贴某个元素，再讨论可选 `anchor`。

Dialog 不用 `anchor`：

- Dialog 的 `host` 是渲染位置。
- 触发它的元素和动作写在 Flow。

Tooltip 例子：

```text
Tooltip force-option
  anchor: Element force-checkbox
  children:
    - Element text "强制重启会中断当前运行。"
```

这里的宿主是 `force-checkbox` 所在的 Panel/Page；Tooltip 不单独写 `host`。

### 4. Dialog 的承载

```rust
pub struct InteractionDialog {
    qname,
    name,
    display_name: String,
    position: String,
    notes: Vec<String>,
    host: ObjectHash,          // InteractionSystemEntry | Page | Panel
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- `host` 必填。
- 桌面应用：一般 `host` = 桌面这个 `InteractionSystemEntry`。
- Web 应用：`host` = `InteractionPage`。
- 页面内嵌对话框：`host` = `InteractionPanel`。
- `host` 表示渲染位置，不表示触发位置；触发由 `InteractionFlow` 描述。
- 如果 `host` 是 `InteractionSystemEntry`，Dialog 进入该入口的 `children`。
- 如果 `host` 是 Page/Panel，Dialog 是覆盖层，不进入 Page/Panel 的 `children`；
  需要枚举时按 `host` 反查，或在后续增加 `hosted` 列表。

### 5. InteractionSystem 字段修正

```rust
pub struct InteractionSystem {
    qname,
    name,
    requirement_system,
    medium,                         // ui | cli
    top_level: Vec<ObjectHash>,     // InteractionSystemEntry | Page | Command | Mode | Flow
    entry_points: Vec<ObjectHash>,  // top_level 子集：InteractionSystemEntry | Page | Command | Mode
}
```

- 删除平铺的 `objects`。
- `top_level` 只列系统顶层对象，不列 Notification、Menu、Tooltip、Panel、
  Dialog、Prompt、Element。
- 这些对象通过 `host`、`children` 或 `anchor` 挂在承载界面上。
- `entry_points` 是 `top_level` 的子集，表示能独立开始的入口。
- `entry_points` 允许 `InteractionSystemEntry`、Page、Command、Mode。
- 为避免和 `InteractionSystemEntry` 混淆，原 `entries` 改名为 `entry_points`。

### 6. 本轮结论

1. Panel 是带标题的容器组，可嵌套；宿主是 Page/Dialog/Panel。
2. Notification 必须有宿主，不能直接挂 `InteractionSystem`。
3. Menu 必须有宿主。
4. Tooltip 用 `anchor` 指向被解释的元素，宿主由 `anchor` 推导。
5. Dialog 有 `host`；桌面场景一般挂桌面 `InteractionSystemEntry`。
6. InteractionSystemEntry 表示系统级 UI 入口；用标准术语写 `description`。
7. InteractionSystem 只列 `top_level`；其他对象通过承载关系挂载。
8. Android 的标准说法是“通知面板（notification shade）”，不是“通知流”。
9. Menu、Notification、Dialog 不用 `anchor`；触发由 Flow 描述。

### 7. 待确认

1. Panel 是否可以作为 `InteractionSystemEntry` 的 children（桌面小组件）。
2. Dialog 在没有桌面入口时，默认 `host` 是 Page 还是 System。
3. `InteractionSystemEntry` 的 children 是否允许 Page（桌面窗口）。
4. `InteractionSystemEntry` 是否允许 Panel（桌面小组件）。
5. `entry_points` 这个改名是否接受。
6. `InteractionSystemEntry` 是否用 `description` 还是 `position`。

## 2026-11-28 定稿：Flow 内联、Dialog 归桌面、Entry 规则

本节取代前面关于 `InteractionFlow` 作为 Arche 对象、`InteractionDialog.host`、
`InteractionNotification.level`、`InteractionSystemEntry` 作为 entry point、
`InteractionSystemEntry.children` 类型限制的描述。

### 1. Flow 不再创建 Arche 对象

```rust
pub struct InteractionFlow {
    function: SymbolHash,       // RequirementFunction qname
    elements: Vec<ObjectHash>,  // 涉及的交互元素/对象
    description: String,        // 文字描述整个流程
}
```

- 不为每个 Flow 创建 Arche 对象；没有 qname、hash、评论。
- 存放在 `InteractionSystem.flows: Vec<InteractionFlow>` 中。
- 每个 `RequirementFunction` 必须有且只有一个 Flow；严格一一对应。
- `function` 必填，必须属于当前系统对应的需求系统。
- `elements` 必填，写这个流程涉及的交互元素/对象。
- `description` 必填，用文字描述流程，不再细化到操作。
- 没有 `steps`、`actor`、`action`、`result`、`branch`。
- 什么时候显示、什么条件下进入哪个界面，都写在 `description` 里。

`elements` 允许的交互对象：

```text
InteractionElement
InteractionSystemEntry
InteractionPage
InteractionPanel
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionCommand
InteractionMode
InteractionPrompt
```

`elements` 至少一项；纯系统流程如果没有任何交互对象，说明它不属于交互设计，
应回到需求空间描述。

### 2. Dialog 的 parent 固定为桌面

```rust
pub struct InteractionDialog {
    qname,
    name,
    display_name,
    position,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- 没有 `host` 字段。
- parent 固定为桌面 `InteractionSystemEntry`。
- 不管当前是否显示，Dialog 都挂在桌面下。
- Dialog 进入桌面 Entry 的 `children`。
- 触发它的元素、什么时候显示，写在对应 Flow 的 `description`。
- 如果系统有 Dialog，必须有桌面 Entry；没有桌面 Entry 就不应该建 Dialog。
- Dialog 不是 `top_level` 对象。

### 3. InteractionSystemEntry

```rust
pub struct InteractionSystemEntry {
    qname,
    name,
    description: String,        // 用行业标准术语说明入口
    children: Vec<ObjectHash>,  // Page | Panel | Dialog | Menu | Notification | Tooltip | Element
}
```

- 不是入口点；不进入 `entry_points`。
- 所有可能显示在它下面的对象都挂在 `children` 下，不管当前是否显示。
- 什么时候显示由 Flow 的文字描述说明。
- `children` 允许：
  ```text
  InteractionPage
  InteractionPanel
  InteractionDialog
  InteractionMenu
  InteractionNotification
  InteractionTooltip
  InteractionElement
  ```
- `children` 非空。
- `description` 必填，用行业标准术语，例如“桌面（desktop）”、
  “Windows 系统托盘（system tray）”、“Android 通知面板（notification shade）”。
- 没有 `host`；parent 是 `InteractionSystem`。
- 一个系统可以有多个 Entry；没有系统级 UI 入口就不建。

### 4. InteractionSystem

```rust
pub struct InteractionSystem {
    qname,
    name,
    requirement_system,
    medium,                         // ui | cli
    top_level: Vec<ObjectHash>,     // InteractionSystemEntry | Page | Command | Mode
    entry_points: Vec<ObjectHash>,  // Page | Command | Mode
    flows: Vec<InteractionFlow>,    // 内联，不是 Arche 对象
}
```

- Flow 不在 `top_level`。
- `InteractionSystemEntry` 在 `top_level`，但不是 entry point。
- `entry_points` 只允许 Page、Command、Mode。
- Page 如果挂在 Entry 下，就不在 `top_level`；`top_level` 只放 parent 是系统的对象。
- Panel、Dialog、Menu、Notification、Tooltip、Prompt、Element 不在 `top_level`。
- Command、Mode 都是系统级对象；`Mode.commands` 只表示可用关系，不是所有权。
- `flows` 严格覆盖当前系统的所有 RequirementFunction。

### 5. Notification

```rust
pub struct InteractionNotification {
    qname,
    name,
    position,
    notes: Vec<String>,
    host: ObjectHash,          // InteractionSystemEntry | Page | Panel | Dialog
    children: Vec<ObjectHash>, // InteractionElement
}
```

- 删除 `level`。不知道怎么用的字段不保留。
- `host` 必填。
- 如果 `host` 是 Entry，Notification 进入该 Entry 的 `children`。
- 如果 `host` 是 Page/Panel/Dialog，Notification 是覆盖层，不进入宿主的 `children`。
- 不设 `anchor`。

### 6. Panel

- Panel 是带标题容器组，可嵌套。
- 宿主可以是 Page、Dialog、Panel 或 `InteractionSystemEntry`。
- 宿主是 Page/Dialog/Panel 时，Panel 进入宿主的 `children`。
- 宿主是 Entry 时，Panel 进入 Entry 的 `children`。
- Panel 的 `children` 允许 Element 和 Panel。
- 每层 Panel 都必须有 `display_name`。
- 不能形成循环。

### 7. CLI

- Command 全部直接属于 `InteractionSystem`，没有 `host` 字段。
- Mode 直接属于 `InteractionSystem`。
- `Mode.commands` 只表示“这个模式能用哪些命令”，不是命令所有权。
- Prompt 有 `host`，只能是 Command 或 Mode。
- Prompt 不允许共享；同一个提问被两个命令使用，就建两个 Prompt 对象。

CLI 全局选项不属于当前模型。如果 CLI 有全局选项，例如
`foundry --project <id> --token <token> task start` 中的 `--project`、`--token`，
需要在 `InteractionSystem` 增加：

```rust
global_parameters: Vec<CommandParameter>, // 仅 medium = cli
```

如果 CLI 没有全局选项，就不加这个字段。

### 8. 对象数量

Flow 不再是 Arche 对象，Entry 是新增对象：

```text
InteractionRoot
InteractionSystem
InteractionSystemEntry
InteractionPage
InteractionPanel
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionCommand
InteractionMode
InteractionPrompt
InteractionElement
```

- Arche 对象类型：13 种。
- 用户可感知的交互对象 kind：39 种
  （Entry 1 + 视觉容器 6 + CLI 表面 3 + Element kind 29）。
- `InteractionFlow` 是内联记录，不计入对象类型。

### 9. 校验

1. 每个 RequirementFunction 恰好一个 Flow；不能缺、不能重。
2. Flow 的 `function` 属于当前系统对应的需求系统。
3. Flow 的 `elements` 至少一项，且每个引用都在当前系统中。
4. Flow 的 `description` 非空。
5. Entry 不是 entry point；`entry_points` 只引用 Page、Command、Mode。
6. Entry 的 `children` 类型合法，非空，无重复。
7. Dialog 的 parent 必须是桌面 Entry；Dialog 必须出现在桌面 Entry 的 `children`。
8. Notification/Menu 的 `host` 类型合法；host 是 Entry 时必须出现在该 Entry 的 `children`。
9. Panel 的 host 链合法，无循环；每层都有 `display_name`。
10. `top_level` 只放 parent 是系统的对象；嵌套对象不能出现在 `top_level`。
11. `entry_points` 是 `top_level` 的子集。
12. `medium` 与对象类型一致：UI 不允许 Command/Mode/Prompt，CLI 不允许视觉容器和 Element。
13. Notification 没有 `level`；不再校验严重级别。

### 10. 待确认

1. CLI 是否需要 `global_parameters`。
2. Flow 的 `elements` 是否只允许 `InteractionElement`，还是允许所有交互对象。
3. 纯系统功能的 Flow 是否允许 `elements` 为空；当前规定至少一项。
4. Page 挂在 Entry 下时，是否还能作为 `entry_points`；当前不能。
5. `entry_points` 这个改名是否接受。
6. `InteractionSystemEntry.description` 是否保持这个名字。
7. Dialog 是否强制要求桌面 Entry；当前强制。

## 2026-11-28 定稿：Command/Mode/Prompt 并入 InteractionElement

本节取代前面把 `InteractionCommand`、`InteractionMode`、`InteractionPrompt`
作为独立 Arche 对象的描述，也取代前面“子命令用完整 `invocation` 表达、
不建层级”的描述。

### 1. 合并

- 删除 `InteractionCommand`、`InteractionMode`、`InteractionPrompt` 三个对象类型。
- 它们成为 `InteractionElement` 的三种 `kind`：
  ```text
  command
  mode
  prompt
  ```
- `InteractionElement` 的 kind 从 29 种变成 32 种：
  - UI 元素 29 种
  - CLI 元素 3 种
- Arche 对象类型从 13 种减少到 10 种：
  ```text
  InteractionRoot
  InteractionSystem
  InteractionSystemEntry
  InteractionPage
  InteractionPanel
  InteractionDialog
  InteractionMenu
  InteractionNotification
  InteractionTooltip
  InteractionElement
  ```
- 用户可感知的交互对象 kind 仍是 39 种：
  - Entry 1
  - 视觉容器 6
  - Element kind 32

### 2. CLI 元素的字段

公共字段仍然是：

```text
name
kind
position
notes: Vec<String>
properties
```

#### kind = command

```text
invocation: String
parameters: Vec<CommandParameter>
subcommands: Vec<ObjectHash> // command 元素
```

- `invocation`：完整命令路径，例如 `issue list`，不含程序名。
- `subcommands`：这个命令的子命令；叶子命令为空。
- 命令组就是 `subcommands` 非空的 command。
- 子命令的 `invocation` 必须以父命令 `invocation` 加一个空格开头，例如
  父命令 `issue`，子命令 `issue list`。
- 一个命令最多只能出现在一个父命令的 `subcommands` 里。
- 同一系统内 `invocation` 不能重复，不能形成循环。
- 子命令仍然是直接挂在 `InteractionSystem` 下的 CLI 元素；
  `subcommands` 只是层级关系，不是包含关系。
- 命令组可以同时有 `parameters` 和 `subcommands`，例如组级选项。
- 别名写在 `notes`。
- `parameters`：位置参数和选项，内联结构，不是独立 Arche 对象。
- `CommandParameter` 字段保持不变：
  ```text
  name: String
  kind: argument | option
  description: String
  required: bool
  value_name: Option<String>
  default: Option<String>
  multiple: Option<bool>
  ```

例子：

```text
kind: command
name: issue
invocation: issue
parameters: []
subcommands:
  - Element issue-list
  - Element issue-get
```

```text
kind: command
name: issue-list
invocation: issue list
parameters:
  - name: --status
    kind: option
    description: 只列出指定状态。
    required: false
    value_name: status
subcommands: []
```

```text
kind: command
name: issue-get
invocation: issue get
parameters:
  - name: id
    kind: argument
    description: Issue ID。
    required: true
subcommands: []
```

#### kind = mode

```text
prompt_text: String
commands: Vec<ObjectHash> // command 元素
```

- `prompt_text`：等待输入时显示的提示，例如 `foundry> `。
- 不叫 `prompt`，避免和 `kind = prompt` 混淆。
- `commands`：这个模式可用的 command 元素；是可用关系，不是所有权。
- `commands` 可以为空，表示接受自由输入；此时 `notes` 说明输入规则。

#### kind = prompt

```text
text: String
input: confirm | text | number | select | secret
options: Vec<String>
default: Option<String>
multiple: Option<bool>
validation: Option<String>
```

- `text`：显示给用户的问题。
- `input`：回答类型。
- `options`：只用于 select；每项写 `值：说明`。
- `default`：可选；confirm 写 yes/no，select 必须是 options 中的值。
- `multiple`：只用于 select；不填默认 false。
- `validation`：只用于 text、number、secret；写约束和错误提示，不写表达式。

### 3. CLI 元素的承载

CLI 没有页面，因此：

- `command`、`mode`、`prompt` 作为 `InteractionElement` 直接挂在
  `InteractionSystem` 顶层。
- 它们不出现在视觉容器里。
- `InteractionSystem.top_level` 对 CLI 系统允许：
  ```text
  InteractionElement (kind = command | mode | prompt)
  ```
- `entry_points` 对 CLI 系统允许：
  ```text
  InteractionElement (kind = command | mode)
  ```
  `prompt` 不是入口点。
- `mode.commands` 引用同一系统中 kind = command 的元素。
- `prompt` 与命令/模式的对应关系由 `InteractionFlow` 说明，不再设 `host`。
- 同一个提问被两个命令使用，就建两个 prompt 元素；不共享。
- 每个 prompt 必须至少出现在一个 Flow 的 `elements` 中；否则是孤立元素。

### 3.1 Mode 是什么

`mode` 是一个持续等待输入的 CLI 交互状态：

- 进入后不立即退出；
- 显示固定的 `prompt_text`；
- 接受一组可用命令，或接受自由输入；
- 直到用户执行退出操作才结束。

它和 command 的区别：

- `command`：一次性调用，执行完就退出。
- `mode`：持续会话，执行完一个命令后回到同一个提示，等待下一个命令。

它和 prompt 的区别：

- `prompt`：问一个问题，等一个回答。
- `mode`：一个命令会话，里面可以连续执行多个命令，也可以再提问。

例子：

```text
kind: mode
name: foundry-shell
position: 进入 Foundry 交互式命令行。
prompt_text: "foundry> "
commands:
  - Element task-start
  - Element task-list
  - Element task-cancel
notes:
  - 输入 exit 或按 Ctrl-D 退出。
```

```text
kind: mode
name: python-repl
position: 进入 Python 交互式解释器。
prompt_text: ">>> "
commands: []
notes:
  - 接受任意 Python 表达式；输入 exit() 退出。
```

什么时候不用 mode：

- 一次性的多步向导：用 `command` + 多个 `prompt`，不要建 mode。
- 单个确认：用 `prompt`，不要建 mode。
- CLI 没有持续交互会话：不建 mode。

`mode` 只有在用户可以直接进入时，才放进 `entry_points`；如果只能由某个命令进入，
它只是被 Flow 引用，不是入口点。

### 4. Prompt 是什么

CLI 的 `prompt` 是命令或模式运行过程中，向用户提问并等待输入的一次交互。

例子：

```text
覆盖已有文件？[y/N]
项目名称：
选择环境：1) dev 2) prod
密码：
端口 [8080]：
```

它不是命令行参数：

- 命令行参数在启动命令时一次性给出，例如 `task start <id> --force`。
- prompt 是启动之后，程序根据当前状态继续问用户。
- prompt 的答案可以影响后续流程。
- 如果 CLI 不向用户提问，就不需要创建 prompt 元素。

### 5. 对象数量

```text
Arche 对象类型：10 种
用户可感知的交互对象 kind：39 种
InteractionFlow：内联记录，不是 Arche 对象
```

### 6. 校验

1. `command`、`mode`、`prompt` 的 `properties` 必须匹配各自 schema。
2. `command.invocation` 非空；同一系统内不能重复；
   `subcommands` 只能引用 command 元素，不能重复、不能形成循环；
   子命令的 `invocation` 必须是父命令 `invocation` 加一个空格再加一段；
   `parameters` 规则同前。
3. `mode.prompt_text` 非空；`mode.commands` 只能引用同一系统的 command 元素。
4. `prompt.text`、`prompt.input` 必填；options、default、multiple、validation 规则同前。
5. CLI 元素只能出现在 medium = cli 的系统。
6. CLI 元素直接挂在 `InteractionSystem` 顶层；不能出现在视觉容器中。
7. `top_level` 对 CLI 系统允许 command、mode、prompt 三种 kind。
8. `entry_points` 对 CLI 系统只允许 command、mode。
9. 每个 prompt 至少被一个 Flow 引用。
10. 每个 RequirementFunction 恰好一个 Flow；规则不变。

### 7. 待确认

1. Prompt 是否允许被多个 Flow 引用；当前要求不共享。
2. CLI 是否需要 `global_parameters`。
3. Flow 的 `elements` 是否只允许 `InteractionElement`；合并后 CLI 元素已经
   是 InteractionElement，范围可以收紧。
4. 纯系统功能的 Flow 是否允许 `elements` 为空；当前要求至少一项。
5. `entry_points` 是否删除；建议删除，启动和显示由 Flow 说明。
6. `command` 是否只存本级命令词（例如 `list`），完整 `invocation` 由
   `subcommands` 链推导；建议这样，去掉完整 `invocation` 的重复。

## 2026-11-28 定稿：interaction 根骨架与子命令层级

本节取代前面关于 `InteractionSystem.flows`、command 的 `invocation` 和
子命令平铺的描述。

### 1. interaction 根骨架

`interaction` 根下面挂两个子骨架：

```text
interaction
├── system    显示系统
│   └── <InteractionSystem>
└── flow      显示流程
    └── <Flow>
```

对象定义：

```rust
pub struct InteractionRoot {
    qname,                    // interaction
    name,
    parent: SymbolHash,       // Root qname
    system: ObjectHash,       // InteractionSystemRoot
    flow: ObjectHash,         // InteractionFlowRoot
}

pub struct InteractionSystemRoot {
    qname,                    // interaction/system
    name,
    parent: SymbolHash,       // interaction
    systems: Vec<ObjectHash>, // InteractionSystem
}

pub struct InteractionFlowRoot {
    qname,                    // interaction/flow
    name,
    parent: SymbolHash,       // interaction
    flows: Vec<InteractionFlow>, // 内联记录
}
```

- `InteractionSystem` 的 qname 是 `interaction/system/<name>`。
- `InteractionSystem` 的 parent 是 `interaction/system`。
- `InteractionSystem` 不再有 `flows` 字段。
- Flow 全部挂在 `interaction/flow` 下，不再挂在某个 System 下。
- `InteractionSystemRoot` 和 `InteractionFlowRoot` 是结构骨架，不是用户可感知的交互对象。

### 2. Flow 仍然不建 Arche 对象

沿用前面的决定：Flow 用文字描述，不为每个 Flow 创建 Arche 对象。

```rust
pub struct InteractionFlow {
    function: SymbolHash,       // RequirementFunction qname
    elements: Vec<ObjectHash>,  // 涉及的交互元素/对象
    description: String,        // 文字描述
}
```

- Flow 记录内联在 `InteractionFlowRoot.flows` 中。
- Flow 没有自己的 qname、hash、评论。
- 每个 RequirementFunction 恰好一个 Flow；严格一一对应。
- Flow 的 `function` 指向需求功能；功能所属系统决定这个 Flow 属于哪个交互系统。
- Flow 的 `elements` 必须属于该交互系统。
- Flow 的 `description` 非空，写完整流程和显示条件。

如果以后要求每个 Flow 有独立 qname、hash、评论，就把 Flow 恢复成对象，
挂在 `interaction/flow/<name>` 下；当前不做。

### 3. 子命令按层级 qname 挂在父命令下

子命令不再平铺，也不再使用完整 `invocation`。

```text
kind: command
name: SymbolHash          // 本级命令词，例如 issue 或 list
parameters: Vec<CommandParameter>
subcommands: Vec<ObjectHash>
```

qname 示例：

```text
interaction/system/<system>/command/issue
interaction/system/<system>/command/issue/list
interaction/system/<system>/command/issue/get
interaction/system/<system>/command/task
interaction/system/<system>/command/task/list
```

- 局部名：`issue`、`list`、`get`、`task`
- `issue/list` 和 `task/list` 是两个不同对象，不会冲突
- `list` 的 parent 是 `issue`
- `issue` 的 `subcommands` 包含 `list`、`get`
- 完整调用：`issue list`、`issue get`
- 描述、`position`、`notes`、Flow 的文字都写完整调用，例如 `issue list`，
  不写单独的 `list`

字段规则：

- 没有 `invocation` 字段；完整路径由父链推导。
- `name` 是这一级的命令词，也是 qname 的最后一段。
- `subcommands` 只引用 command 元素。
- 同一父命令下 `name` 不能重复；不同父命令下可以同名。
- 一个 command 最多只能有一个父 command。
- 不能形成循环。
- 根 command 的 parent 是 `InteractionSystem`；子命令的 parent 是父 command。
- 根 command、Mode、Prompt 直接挂 `InteractionSystem`；子命令不直接挂系统。
- `InteractionSystem.top_level` 只放根 command、Mode、Prompt。
- 子命令不进入 `top_level`。
- 命令组可以同时有 `parameters` 和 `subcommands`。
- 别名写在 `notes`。
- command 元素通过 `subcommands` 拥有子 command，这是 command 特有的包含关系，
  不是通用 `children`。

### 4. 对象数量

```text
InteractionRoot
InteractionSystemRoot
InteractionFlowRoot
InteractionSystem
InteractionSystemEntry
InteractionPage
InteractionPanel
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionElement
```

- Arche 对象类型：12 种。
- `InteractionFlow` 内联，不计入对象类型。
- 用户可感知的交互对象 kind：39 种（Entry 1 + 视觉容器 6 + Element 32）。

### 5. 校验

1. `InteractionRoot` 必须有且只有一个 `system` 和一个 `flow`。
2. `InteractionSystemRoot` 的 parent 是 `interaction`；`InteractionFlowRoot` 的 parent 是 `interaction`。
3. `InteractionSystem` 的 parent 是 `interaction/system`；qname 是 `interaction/system/<name>`。
4. `InteractionSystem` 不再有 `flows`；Flow 只能出现在 `InteractionFlowRoot.flows`。
5. 每个 RequirementFunction 恰好一个 Flow；Flow 的 `function` 必须存在。
6. Flow 的 `elements` 属于该功能对应的交互系统。
7. command 的 qname 必须反映父子层级；子命令 parent 是父 command。
8. 同一父命令下 command 的 `name` 不能重复。
9. 一个 command 最多出现在一个父命令的 `subcommands` 中。
10. `subcommands` 不能形成循环。
11. 根 command、Mode、Prompt 的 parent 是 `InteractionSystem`。
12. `top_level` 不包含子命令。
13. 描述性文字使用完整命令路径，例如 `issue list`；这是写作规则，不做表达式校验。

### 6. 待确认

1. Flow 是否永远内联；如果以后需要独立 qname/hash/评论，再改对象。
2. `entry_points` 是否删除；建议删除，启动和显示由 Flow 说明。
3. CLI 是否需要 `global_parameters`。
4. Flow 的 `elements` 是否只允许 `InteractionElement`；合并后 CLI 元素已经是 InteractionElement。
5. 纯系统功能的 Flow 是否允许 `elements` 为空；当前要求至少一项。
6. Prompt 是否允许被多个 Flow 引用；当前要求不共享。

## 2026-11-28 定稿：Flow 对象化与 InteractionFlowDirectory

本节取代前面“Flow 内联、不是 Arche 对象”的描述。

### 1. Flow 是独立 Arche 对象

```rust
pub struct InteractionFlow {
    qname: SymbolHash,          // interaction/flow/<目录...>/<功能名>
    name: SymbolHash,           // 必须等于对应 RequirementFunction 的 name
    parent: SymbolHash,         // InteractionFlowRoot | InteractionFlowDirectory
    function: SymbolHash,       // RequirementFunction qname
    elements: Vec<ObjectHash>,  // 涉及的交互元素/对象
    description: String,        // 文字描述整个流程
}
```

- Flow 现在有 qname、hash、评论。
- `name` 必须等于对应功能的名字，不加 `-flow`、不翻译、不改写。
- qname 的最后一段必须等于 `name`。
- `function` 必填，必须存在，并且属于当前交互系统对应的需求系统。
- `elements` 必填，至少一项；每个引用都在该功能对应的交互系统中。
- `description` 必填，用文字描述完整流程、显示条件和分支。
- 每个 RequirementFunction 恰好一个 Flow；严格一一对应。
- Flow 的 `name` 相同但目录不同是允许的；`issue/start` 和 `task/start` 可以通过目录区分。
- 同一目录下不能同时存在同名的 Flow 或 Directory。

### 2. InteractionFlowDirectory

```rust
pub struct InteractionFlowDirectory {
    qname: SymbolHash,            // interaction/flow/<目录...>
    name: SymbolHash,
    parent: SymbolHash,           // InteractionFlowRoot | InteractionFlowDirectory
    directories: Vec<ObjectHash>, // InteractionFlowDirectory
    flows: Vec<ObjectHash>,       // InteractionFlow
}
```

- Directory 是纯组织对象，不是用户可感知的交互对象。
- 智能体可以用它按系统、模块、功能组等组织 Flow。
- Directory 可以嵌套。
- 同一父节点下的 Directory 名和 Flow 名不能重复。
- 不能形成循环。
- Directory 不设 `description`、`position`、`notes`；名字本身就表达组织方式。
- 如果某个目录需要解释，用更清楚的名字，不加描述字段。

### 3. InteractionFlowRoot

```rust
pub struct InteractionFlowRoot {
    qname: SymbolHash,            // interaction/flow
    name: SymbolHash,
    parent: SymbolHash,           // interaction
    directories: Vec<ObjectHash>, // InteractionFlowDirectory
    flows: Vec<ObjectHash>,       // InteractionFlow
}
```

- Flow 可以直接挂在 `interaction/flow` 下，也可以放进 Directory。
- `InteractionFlowRoot` 的 parent 是 `interaction`。
- Directory 的 parent 是 `InteractionFlowRoot` 或另一个 Directory。
- Flow 的 parent 是 `InteractionFlowRoot` 或 Directory。

### 4. qname 示例

```text
interaction/flow
interaction/flow/task
interaction/flow/task/start
interaction/flow/task/cancel
interaction/flow/issue
interaction/flow/issue/create
```

对应：

```text
Function task/start  -> Flow interaction/flow/task/start, name = start
Function task/cancel -> Flow interaction/flow/task/cancel, name = cancel
Function issue/create -> Flow interaction/flow/issue/create, name = create
```

- `task/start` 和 `issue/start` 不冲突，因为目录不同。
- Flow 的 `name` 都是 `start`，都与对应功能同名。

### 5. 与 System 的关系

- `InteractionSystem` 不再有 `flows` 字段。
- Flow 不挂在 System 下，只挂在 `interaction/flow` 下。
- Flow 通过 `function` 找到所属需求系统，再映射到对应交互系统。
- Flow 的 `elements` 必须属于这个交互系统。
- `InteractionSystem` 的 `top_level`、页面、元素、Entry 都不包含 Flow。

### 6. 对象数量

```text
InteractionRoot
InteractionSystemRoot
InteractionFlowRoot
InteractionSystem
InteractionSystemEntry
InteractionPage
InteractionPanel
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionElement
InteractionFlow
InteractionFlowDirectory
```

- Arche 对象类型：14 种。
- 用户可感知的交互对象 kind：39 种
  （Entry 1 + 视觉容器 6 + Element 32）。
- Flow、FlowDirectory、SystemRoot、FlowRoot 不是用户可感知的交互对象。

### 7. 校验

1. Flow 的 `name` 必须等于 `function` 的本地名。
2. Flow 的 qname 最后一段必须等于 `name`。
3. Flow 的 parent 必须是 `InteractionFlowRoot` 或 `InteractionFlowDirectory`。
4. 每个 RequirementFunction 恰好一个 Flow；不能缺、不能重。
5. Flow 的 `function` 存在，并且属于当前交互系统对应的需求系统。
6. Flow 的 `elements` 至少一项，且都属于同一个交互系统。
7. Directory 和 Flow 不能形成循环。
8. 同一父节点下 Directory 名和 Flow 名不能重复。
9. Directory 的 parent 只能是 `InteractionFlowRoot` 或另一个 Directory。
10. `interaction/flow` 下不能出现非 Flow/Directory 对象。
11. Flow 的 `description` 非空。
12. Flow 的 `name` 和 `qname` 必须同步：改名时同时改 qname 和 `name`。

### 8. 待确认

1. Directory 的命名是否要按系统/模块固定规则，还是由智能体自由组织。
2. 同一系统有同名功能时，是否强制按模块建 Directory 区分。
3. Flow 的 `elements` 是否只允许 `InteractionElement`，还是允许 Page/Dialog 等表面。
4. 纯系统功能的 Flow 是否允许 `elements` 为空；当前要求至少一项。
5. `entry_points` 是否删除；建议删除，启动和显示由 Flow 说明。
6. CLI 是否需要 `global_parameters`。
7. Prompt 是否允许被多个 Flow 引用；当前要求不共享。

## 2026-11-28 定稿：System 顶层、删除 Entry/Prompt、Dialog modal

本节取代前面关于 `InteractionSystemEntry`、`entry_points`、`Prompt`、
`Dialog.host`、`Flow.elements` 限制、CLI `global_parameters` 的描述。

### 1. InteractionSystem 用 top_level + entry

```rust
pub struct InteractionSystem {
    qname,
    name,
    requirement_system,
    medium,                         // ui | cli
    top_level: Vec<ObjectHash>,     // 所有顶级对象，包括全部 Page
    entry: SymbolHash,              // 入口对象 qname
}
```

- `top_level` 保留，列出这个系统所有顶级对象。
- 所有 Page 都必须出现在 `top_level` 中。
- `top_level` 还允许 Dialog、根 command、Mode。
- Panel、Menu、Notification、Tooltip、Element 不进入 `top_level`；它们有各自的宿主。
- CLI 子命令不进入 `top_level`；它们挂在父 command 下。
- 删除 `entries` / `entry_points`。
- 新增 `entry: SymbolHash`，是 qname，不是列表。
- `entry` 指向启动系统进入的那个交互对象。
- `entry` 允许任何用户可感知的交互对象：Page、Dialog、Panel、Menu、
  Notification、Tooltip、Element、command、mode。
- `entry` 不必是 `top_level` 对象；可以指向嵌套元素。
- `entry` 必须属于当前系统；不能指向 Flow、FlowDirectory、Root、System 等结构对象。
- 一个系统只有一个 `entry`。
- `InteractionSystem` 不再有 `flows`。

### 2. 删除 InteractionSystemEntry

- 删除 `InteractionSystemEntry` 对象类型。
- 不再有桌面、托盘、通知面板这类系统级 Entry 对象。
- 所有宿主关系改为：
  - Panel：Page / Dialog / Panel
  - Menu：Page / Panel / Dialog
  - Notification：Page / Panel / Dialog
  - Tooltip：由 `anchor` 元素所在的容器决定
  - Element：Page / Panel / Dialog / Menu / Notification / Tooltip
  - Dialog：顶级对象，进入 `top_level`
- Flow 的 `elements` 不再允许 `InteractionSystemEntry`。

### 3. Dialog

```rust
pub struct InteractionDialog {
    qname,
    name,
    display_name,
    position,
    notes: Vec<String>,
    modal: bool,                // 必填
    children: Vec<ObjectHash>,  // InteractionElement | InteractionPanel
}
```

- Dialog 是顶级对象，进入 `InteractionSystem.top_level`。
- 删除 `host`。
- `modal` 必填：`true` 表示模态，`false` 表示非模态。
- 触发 Dialog 的元素、什么时候显示、关闭方式，写在 Flow 的 `description`。
- Dialog 的 `children` 允许 Element 和 Panel。
- Menu、Notification 可以以 Dialog 为宿主。

### 4. 删除 Prompt

- 删除 `InteractionElement` 的 `prompt` kind。
- CLI 交互元素只剩：
  ```text
  command
  mode
  ```
- 不再有 Prompt 对象、Prompt 字段、Prompt host、Prompt 共享规则。
- Mode 的 `prompt_text` 保留，它只是等待输入时的提示字符串。
- CLI 运行中的提问和回答，写在对应 Flow 的 `description` 里。
- `InteractionElement` kind 从 32 种减少到 31 种：
  - UI 元素 29 种
  - command
  - mode

### 5. Flow 的 elements

```rust
pub struct InteractionFlow {
    qname,                    // interaction/flow/<目录...>/<功能名>
    name,                     // 必须等于 RequirementFunction.name
    parent,                   // InteractionFlowRoot | InteractionFlowDirectory
    function: SymbolHash,     // RequirementFunction qname
    elements: Vec<ObjectHash>, // 允许所有用户可感知的交互对象
    description: String,
}
```

- `elements` 允许：
  ```text
  InteractionElement
  InteractionPage
  InteractionPanel
  InteractionDialog
  InteractionMenu
  InteractionNotification
  InteractionTooltip
  InteractionCommand / InteractionMode 对应 command、mode kind
  ```
- 不允许 Flow、FlowDirectory、Root、System 等结构对象。
- `elements` 至少一项。
- 必须列出用户在流程中实际发生交互的元素：
  - 用户点了按钮，就要写按钮；
  - 用户输入了内容，就要写输入框；
  - 用户执行了命令，就要写 command；
  - 用户看到了通知，就要写 notification。
- 不能只列 Page、Dialog、Panel、Menu、Notification、Tooltip 等容器；
  容器可以列，但必须同时列出用户实际操作的基本元素。
- 至少包含一个 `InteractionElement`，例如按钮、输入框、表格、command、mode。
- `elements` 中的对象必须属于该功能对应的交互系统。
- 纯系统功能的处理见第 10 节。

### 6. Flow Directory 与 FlowRoot

- Directory 名字由智能体自由组织，不按固定系统/模块规则。
- Directory 名和 Flow 名在同一父节点下不能重复。
- 同一系统有同名功能时，智能体用 Directory 区分。
- `InteractionFlowRoot` 允许直接挂 Flow，也允许挂 Directory。
- Directory 可以嵌套，不能形成循环。
- Directory 只做组织，不是用户可感知的交互对象。
- Directory 不设 `description`、`position`、`notes`；用名字表达组织方式。

### 7. Mode.commands 只列父命令

- `Mode.commands` 只列根 command，不列子 command。
- 引用一个根 command 时，它的全部子命令隐式包含在模式中。
- 子命令不能出现在 `commands` 中；出现即报错。
- 如果模式只想开放某个子命令，当前模型不支持部分开放；要么开放整个根命令，
  要么这个根命令不列。

### 8. CLI 全局选项

- 不增加 `global_parameters`。
- CLI 全局选项如果出现，写在系统级 `notes` 或对应 Flow 的 `description` 中。

### 9. 对象数量

```text
InteractionRoot
InteractionSystemRoot
InteractionFlowRoot
InteractionSystem
InteractionPage
InteractionPanel
InteractionDialog
InteractionMenu
InteractionNotification
InteractionTooltip
InteractionElement
InteractionFlow
InteractionFlowDirectory
```

- Arche 对象类型：13 种。
- 用户可感知的交互对象 kind：37 种
  （视觉容器 6 + Element kind 31）。
- Flow、FlowDirectory、SystemRoot、FlowRoot、Root 不是用户可感知的交互对象。

### 10. 没有用户可见交互的功能

“纯系统功能”不是需求模型里的术语，只是这里的简写，准确说法是：

> 没有任何用户可见界面或命令行元素的功能。

判断标准：

- `RequirementFunction.function_type` 是 action 或 notification；
- 发起者是系统，不是用户；
- 用户看不到页面、按钮、输入框、命令、通知等内容。

属于这一类的例子：

- 系统每天凌晨归档过期任务；
- 系统定时重算统计；
- 系统在后台向外部服务同步数据；
- 系统发送一封不经过产品界面的邮件。

不属于这一类的例子：

- 系统弹出“同步完成”通知：用户能看到通知。
- 系统刷新任务列表：用户能看到列表变化。
- 系统写入审计日志但没有人能看到：如果确实没有任何界面消费，属于这一类；
  如果日志页面能看到，就不属于。

决定：不建 Flow。

- 交互设计只覆盖有用户可见交互的功能。
- 没有用户可见交互的功能，其行为由 `RequirementFunction` 的 effects 描述。
- 不为这类功能创建空 `elements` 的 Flow。
- 因此 Flow 的 `elements` 始终至少一项，且至少包含一个基本元素。
- 有用户可见交互的功能仍然严格一一对应一个 Flow；没有的不建。

### 11. 校验

1. `top_level` 必须包含所有 Page。
2. `top_level` 只允许 Page、Dialog、根 command、Mode。
3. `entry` 必须存在，且指向当前系统中的交互对象；不要求是 `top_level`。
4. 删除 `entries` / `entry_points`；不再校验入口列表。
5. 不存在 `InteractionSystemEntry` 对象。
6. Dialog 必须有 `modal` 布尔值。
7. Menu/Notification 的 `host` 只能是 Page、Panel、Dialog。
8. Panel 的宿主只能是 Page、Dialog、Panel。
9. `prompt` kind 不存在；出现即报错。
10. Flow 的 `name` 等于对应功能名；qname 最后一段等于 `name`。
11. Flow 的 `elements` 至少一项，且至少包含一个 `InteractionElement`；
    并按写作规则列出用户在流程中实际发生交互的全部基本元素（例如点击的按钮）。
12. Flow 的 `elements` 不允许结构对象。
13. Mode.commands 只能列根 command；子命令隐式包含，不能显式列出。
14. 有用户可见交互的 RequirementFunction 恰好一个 Flow；没有用户可见交互的功能不建
    Flow，也不允许空 `elements` 的 Flow。
15. 不存在 `global_parameters` 字段。

### 12. 待确认

1. 纯系统功能：不建 Flow，还是允许空 `elements` 的 Flow。
2. Dialog 作为顶级对象是否正确；是否应该挂 Page/Panel。
3. `entry` 允许指向哪些类型：Page、Dialog、根 command、Mode，还是只允许 Page/command。
4. `top_level` 是否还允许其他类型，例如直接挂在系统下的 Element。
5. Flow 的 `elements` 中“至少一个基本元素”是否足够，还是要校验列全所有涉及元素。
6. `Mode.commands` 父命令和子命令同时列出时，是报错还是去重。
