# 交互空间与交互对象设计（v1）

- 日期：2026-11-28
- 状态：设计版本；对象、字段和承载关系已按讨论定稿
- 说明：本文是整理后的版本；原讨论记录见 `2026-11-28-interaction-space.md`

## 1. 定位

交互设计是文档，不是运行时契约。

- Arche 只保存对象、校验结构、渲染文档。
- 不执行行为，不解析表达式，不生成代码。
- 程序员读取交互设计，决定如何实现界面或 CLI。
- 交互空间独立于需求空间，依赖方向是 `interaction -> requirement`。
- 一个 `RequirementSystem` 对应一个 `InteractionSystem`。

## 2. 总体结构

```text
interaction
├── system                         InteractionSystemRoot
│   └── <InteractionSystem>
│       ├── Page
│       │   ├── Panel（可嵌套）
│       │   ├── Element
│       │   ├── Menu
│       │   ├── Notification
│       │   └── Tooltip
│       ├── Dialog
│       │   ├── Panel（可嵌套）
│       │   ├── Element
│       │   ├── Menu
│       │   ├── Notification
│       │   └── Tooltip
│       ├── command（可含子命令）
│       └── mode
└── flow                           InteractionFlowRoot
    ├── InteractionFlowDirectory（可嵌套）
    └── InteractionFlow
```

- 交互对象和 Flow 分成两个子骨架。
- System 只放在 `interaction/system` 下。
- Flow 只放在 `interaction/flow` 下。
- 没有 `InteractionSystemEntry`。
- 没有 `Prompt`。

## 3. 根与骨架

### 3.1 InteractionRoot

```rust
pub struct InteractionRoot {
    qname,                    // interaction
    name,
    parent: SymbolHash,       // Root qname
    system: ObjectHash,       // InteractionSystemRoot
    flow: ObjectHash,         // InteractionFlowRoot
}
```

### 3.2 InteractionSystemRoot

```rust
pub struct InteractionSystemRoot {
    qname,                    // interaction/system
    name,
    parent: SymbolHash,       // interaction
    systems: Vec<ObjectHash>, // InteractionSystem
}
```

### 3.3 InteractionFlowRoot

```rust
pub struct InteractionFlowRoot {
    qname,                    // interaction/flow
    name,
    parent: SymbolHash,       // interaction
    directories: Vec<ObjectHash>, // InteractionFlowDirectory
    flows: Vec<ObjectHash>,       // InteractionFlow
}
```

### 3.4 InteractionFlowDirectory

```rust
pub struct InteractionFlowDirectory {
    qname,                    // interaction/flow/<目录...>
    name,
    parent: SymbolHash,       // InteractionFlowRoot | InteractionFlowDirectory
    directories: Vec<ObjectHash>,
    flows: Vec<ObjectHash>,
}
```

- 纯组织对象，不是用户可感知的交互对象。
- 名字由智能体自由组织，不强制按系统或模块命名。
- 可以嵌套，不能形成循环。
- 同一父节点下 Directory 名和 Flow 名不能重复。
- 不设 `description`、`position`、`notes`。

## 4. InteractionSystem

```rust
pub struct InteractionSystem {
    qname,                    // interaction/system/<name>
    name,
    parent: SymbolHash,       // interaction/system
    requirement_system: SymbolHash,
    medium: u8,               // ui | cli
    top_level: Vec<ObjectHash>, // 所有顶级对象
    entry: SymbolHash,        // 入口对象 qname
}
```

规则：

- 与 `RequirementSystem` 一一对应。
- `name` 与需求系统同名。
- `top_level` 列出系统所有顶级对象。
- 所有 Page 都必须出现在 `top_level`。
- `top_level` 允许 Page、Dialog、根 command、Mode。
- Panel、Menu、Notification、Tooltip、Element 不进入 `top_level`。
- CLI 子命令不进入 `top_level`，挂在父 command 下。
- `entry` 是一个 qname，不是列表；一个系统只有一个入口。
- `entry` 可以指向当前系统中任何用户可感知的交互对象：
  Page、Dialog、Panel、Menu、Notification、Tooltip、Element、command、mode。
- `entry` 不必是 `top_level` 对象，可以指向嵌套元素。
- `entry` 不能指向 Flow、FlowDirectory、Root、System 等结构对象。
- 没有 `entries`、`entry_points`、`flows`。
- 没有 `InteractionSystemEntry`。

## 5. 视觉容器

> **已被 §11 之前的 2026-11-28 补充取代**：下面 5.2-5.7 把 Page/Panel/Dialog/Menu/Notification/Tooltip
> 描述为独立对象类型。定稿后的模型是「7 种对象 + `InteractionElementKind` 的容器 kind」：容器是
> InteractionElement 的一种 kind，由 `data` 里的具体结构承载（例如 `InteractionDialogData { modal }`），
> 不再是独立对象。§9.3 的容器校验与 §10 的对象数量同样按旧模型书写，实现时以补充节为准。

### 5.1 共同规则

- `children` 有序，非空，无重复。
- 元素不能包含下级对象。
- 容器不设 `layout`、`states`、`route`、`users`、`functions`、`stories`、`operations`、`action`、`target`。
- 权限来自需求功能的前置条件；布局和实现由程序员负责。

### 5.2 Page

```rust
pub struct InteractionPage {
    qname,                    // interaction/system/<system>/page/<name>
    name,
    display_name: String,
    position: String,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- 顶级对象，进入 `InteractionSystem.top_level`。
- `display_name` 是页面标题。

### 5.3 Panel

```rust
pub struct InteractionPanel {
    qname,                    // <host>/panel/<name>
    name,
    display_name: String,      // 组标题，必填
    position: String,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- 带标题的容器组。
- 宿主是 Page、Dialog 或另一个 Panel。
- 可以嵌套，不能形成循环。
- 每层 Panel 都必须有 `display_name`。
- 不单独设 `host`；parent/children 表达宿主。

### 5.4 Dialog

```rust
pub struct InteractionDialog {
    qname,                    // interaction/system/<system>/dialog/<name>
    name,
    display_name: String,
    position: String,
    notes: Vec<String>,
    modal: bool,               // 必填
    children: Vec<ObjectHash>, // InteractionElement | InteractionPanel
}
```

- 顶级对象，进入 `InteractionSystem.top_level`。
- `modal`：true 模态，false 非模态。
- 没有 `host`。
- 触发元素、显示条件、关闭方式写在 Flow。

### 5.5 Menu

```rust
pub struct InteractionMenu {
    qname,                    // <host>/menu/<name>
    name,
    position: String,
    notes: Vec<String>,
    host: ObjectHash,          // Page | Panel | Dialog
    children: Vec<ObjectHash>, // InteractionElement
}
```

- 浮层，必须说明宿主界面。
- 没有 `display_name`；菜单标题或分组标题用 `text` 子元素。
- 触发菜单的元素和操作由 Flow 描述。
- 不设 `anchor`、`selection`、`multiple`、`placement`。

### 5.6 Notification

```rust
pub struct InteractionNotification {
    qname,                    // <host>/notification/<name>
    name,
    position: String,
    notes: Vec<String>,
    host: ObjectHash,          // Page | Panel | Dialog
    children: Vec<ObjectHash>, // InteractionElement
}
```

- 必须说明宿主界面，不能是系统级独立对象。
- 没有 `display_name`；标题和正文用 `text` 子元素。
- 没有 `level`；严重程度写在 `position` 或 `notes`。
- 不设 `duration`、`dismissible`、`placement`、`channel`、`anchor`。

### 5.7 Tooltip

```rust
pub struct InteractionTooltip {
    qname,                    // <anchor 所在宿主>/tooltip/<name>
    name,
    position: String,
    notes: Vec<String>,
    anchor: ObjectHash,        // InteractionElement，被提示的元素
    children: Vec<ObjectHash>, // InteractionElement
}
```

- `anchor` 必填，指向被提示的元素。
- 宿主由 `anchor` 元素所在的容器推导，不单独存 `host`。
- `anchor` 必须与 Tooltip 在同一系统。
- 不设 `display_name`、`placement`、`delay`、`interactive`。

## 6. InteractionElement

### 6.1 公共字段

> **§6.1 / §6.3 / §6.5 的 `properties` 模型已被 §11「每个 Element kind 一个独立 Rust 类型」取代。**
> 两节不能同时实现：定稿是 `common: InteractionElementCommon` + `data: InteractionElementData`，
> 按 kind 拆分到具体 data 结构体、不再有 `properties`，解析/写入也不再校验「properties 的键与
> schema 一致」。实现按 §11 走；本节与 §6.5 保留为迁移前的设计记录。

```rust
pub struct InteractionElement {
    qname,
    name,
    kind,                    // 37 种之一（29 基本元素 + 6 容器 + command/mode），kebab-case
    position: String,        // 一句话说明元素作用
    notes: Vec<String>,      // 特殊状态、替代文本、回退、边界说明
    properties,              // 按 kind 定义，键为 snake_case
}
```

- `kind` 必须是合法的 element kind。**§6.1 与 §6.2 的「31 种」已被 §11 取代**：page / panel /
  dialog / menu / notification / tooltip 也是 element kind，`InteractionElementKind::ALL` 现在是
  37 种（29 个基本元素 + 6 个容器 + command / mode），`arche create interaction-page|dialog|
  panel|menu|notification|tooltip` 产生的就是这些 kind。
- `properties` 的键必须与该 kind 的 schema 完全匹配。
- `position` 必填且非空。
- `notes` 可选；每条非空。
- 只有容器 kind 有 `children`；基本元素没有。
- command 元素通过 `subcommands` 拥有子 command。

### 6.2 基本 element kind（29 种；容器 kind 见 §11）

> 下表只列基本元素。容器（page / panel / dialog / menu / notification / tooltip）与
> command / mode 见 §11，同样是 element kind。

`?` 表示可选。不填表示默认值、无约束或不适用。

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
| `command` | `parameters`, `subcommands` |
| `mode` | `prompt_text`, `commands` |

### 6.3 字段语义

文案类：

| 字段 | 用途 |
|---|---|
| `text` | 按钮、链接、标记上的可见文字 |
| `label` | 字段或控件的标签 |
| `content` | 静态文本内容 |
| `placeholder` | 空值时的输入提示 |
| `options_description` | 固定选项列表，或数据来源说明 |
| `columns` | 表格列名和顺序 |
| `toolbar` | 富文本允许的格式能力 |
| `validation` | 校验规则和错误提示；不写表达式 |
| `format` | 日期/时间的显示格式 |
| `language` | 代码编辑器的语言 |

约束类：

| 字段 | 用途 |
|---|---|
| `required` | 是否必填；不填默认 false |
| `default` | 固定默认值；只写设计决定的固定值 |
| `min` / `max` | 数值范围 |
| `step` | 数值步长；不填默认 1 |
| `multiple` | 是否多选/多文件；不填默认 false |
| `selection` | `none`、`single`、`multiple`；不填默认 `none` |
| `accept` | 允许上传的文件类型 |
| `max_size` | 单个文件大小上限 |
| `rows` | 文本域可见行数；不填默认 3 |
| `page_size` | 每页条数 |
| `orientation` | 分割线方向；不填默认 `horizontal` |

描述类：

| 字段 | 用途 |
|---|---|
| `chart_type` | `line`、`bar`、`pie`、`area`、`scatter` |
| `data_description` | 展示什么数据；不写查询、API 或实际数据 |
| `axes_description` | 坐标轴含义 |
| `value_description` | 进度值的含义和范围 |
| `item_description` | 列表每一项显示什么 |
| `node_description` | 树节点显示什么 |

CLI 字段：

| 字段 | 用途 |
|---|---|
| `parameters` | command 的位置参数和选项 |
| `subcommands` | command 的子命令 |
| `prompt_text` | mode 等待输入时显示的提示 |
| `commands` | mode 可用的根 command |

### 6.4 删除的字段

| 字段 | 处理 |
|---|---|
| `source`（Image/Avatar） | 删除；URL 或图片数据在设计阶段不可知 |
| `alt` / `alt_spec` | 删除；替代文本写入 `notes` |
| 实际选项数组 | 删除；用 `options_description` |
| 具体日期 `min` / `max` | 删除；用 `validation` 说明范围 |
| 日期/时间 `default` | 删除；用 `notes` 写“默认今天”等规则 |
| `max_length` / `pattern` | 合并进 `validation` |
| `searchable`（Combobox） | 删除 |
| `style` / `color` / `size` / `icon` | 删除 |
| `action` / `target` / `operation` | 删除；行为写在 Flow |
| `visible_when` / `enabled_when` / `busy_when` | 删除；写 `notes` 或 Flow |
| `children` | 删除；元素不能包含下级对象 |
| `tone`（Badge） | 删除 |
| `level`（Notification） | 删除 |

### 6.5 校验

1. `kind` 必须是 37 种之一（29 个基本元素 + 6 个容器 + command / mode，见 §11）。
2. `properties` 的键必须与 kind 的 schema 一致；未定义字段报错。
3. 必填字段必须存在且非空。
4. 不允许 `source`、URL、API、查询语句或实际数据值。
5. 不允许把 `alt` 作为字段；替代文本必须在 `notes`。
6. 不允许实际动态选项数组；只能写 `options_description`。
7. 不允许具体日期范围字段；只能写 `validation` 或 `notes`。
8. `position` 非空；`notes` 中每条非空。
9. 不允许表达式、脚本、代码或条件 DSL。
10. 元素上不允许 `action`、`target`、`operation`、`visible_when`、`enabled_when`、`busy_when`。
11. ui(medium) 系统的 top_level 只允许 page 与 dialog；其余 UI 元素必须在视觉容器中。
12. CLI 的 command、mode 直接挂在 `InteractionSystem` 顶层。
13. command 的子命令通过 `subcommands` 挂在父 command 下，不进入系统 `top_level`。

## 7. CLI 元素

### 7.1 command

```text
kind: command
name: SymbolHash          // 本级命令词
parameters: Vec<CommandParameter>
subcommands: Vec<ObjectHash>
```

qname：

```text
interaction/system/<system>/command/issue
interaction/system/<system>/command/issue/list
interaction/system/<system>/command/task
interaction/system/<system>/command/task/list
```

规则：

- `issue/list` 和 `task/list` 不冲突；对象身份是 qname。
- `name` 是这一级命令词，例如 `issue`、`list`。
- 没有 `invocation` 字段；完整路径由父链推导。
- 描述、`position`、`notes`、Flow 文字都使用完整调用，例如 `issue list`。
- 同一父命令下 `name` 不能重复；不同父命令下可以同名。
- 一个 command 最多只能有一个父 command。
- 不能形成循环。
- 根 command 的 parent 是 `InteractionSystem`；子命令的 parent 是父 command。
- 根 command 进入系统 `top_level`；子命令不进入。
- 命令组可以同时有 `parameters` 和 `subcommands`。
- 别名写在 `notes`。

`CommandParameter`：

```text
name: String
kind: argument | option
description: String
required: bool
value_name: Option<String>
default: Option<String>
multiple: Option<bool>
```

- 位置参数写值名，例如 `task-id`。
- 选项写 `--force`，有短名时写 `-f, --force`。
- `value_name` 只用于带值选项；flag 省略。
- `required` 必填。
- `default` 只允许出现在非必填参数上。
- `multiple` 不填默认 false。

### 7.2 mode

```text
kind: mode
prompt_text: String
commands: Vec<ObjectHash> // 根 command
```

- 持续等待输入的 CLI 交互状态。
- `prompt_text` 是会话提示，例如 `foundry> `。
- `commands` 只列根 command，不列子 command。
- 引用根 command 时，全部子命令隐式可用。
- 子命令出现在 `commands` 中直接报错。
- 当前不支持只开放某个子命令；要么开放整个根命令，要么不列。
- Mode 直接挂在系统顶层。

### 7.3 Prompt

- 没有 `prompt` kind。
- CLI 运行中的提问和回答写在对应 Flow 的 `description`。
- 没有 Prompt 对象、Prompt 字段、Prompt 共享规则。

### 7.4 CLI 全局选项

- 不建模 `global_parameters`。
- 全局选项如果出现，写在系统级 `notes` 或对应 Flow 的 `description`。

## 8. Flow

### 8.1 InteractionFlow

```rust
pub struct InteractionFlow {
    qname,                    // interaction/flow/<目录...>/<功能名>
    name: SymbolHash,         // 必须等于 RequirementFunction.name
    parent: SymbolHash,       // InteractionFlowRoot | InteractionFlowDirectory
    function: SymbolHash,     // RequirementFunction qname
    elements: Vec<ObjectHash>, // 涉及的交互对象
    description: String,      // 文字描述整个流程
}
```

规则：

- Flow 是 Arche 对象，有 qname、hash、评论。
- `name` 必须等于对应功能的名字；不加 `-flow`，不翻译，不改写。
- qname 最后一段必须等于 `name`。
- `function` 必填，必须存在，并且属于当前交互系统对应的需求系统。
- `elements` 至少一项；每个引用都属于该功能对应的交互系统。
- `elements` 允许所有用户可感知的交互对象：
  Page、Panel、Dialog、Menu、Notification、Tooltip、Element、command、mode。
- `elements` 不允许 Flow、FlowDirectory、Root、System 等结构对象。
- 必须列出用户在流程中实际发生交互的元素：
  - 用户点了按钮，就写按钮；
  - 用户输入了内容，就写输入框；
  - 用户执行了命令，就写 command；
  - 用户看到了通知，就写 notification。
- 可以同时列 Page、Dialog 等容器，但不能用容器代替具体元素。
- 至少包含一个 `InteractionElement`。
- `description` 必填，写完整流程、显示条件、失败和分支。
- 有用户可见交互的 RequirementFunction 恰好一个 Flow。
- 没有用户可见交互的功能不建 Flow，不允许空 `elements` 的 Flow。

### 8.2 纯后台功能

“没有用户可见交互的功能”指：

- 发起者是系统，不是用户；
- 用户看不到页面、按钮、输入框、命令、通知；
- 只有后台行为。

例如：

- 系统每天凌晨归档过期任务；
- 系统定时重算统计；
- 系统在后台同步外部数据；
- 系统发送一封不经过产品界面的邮件。

这类功能不建 Flow；行为由 `RequirementFunction` 的 effects 描述。

### 8.3 FlowDirectory

- 名字由智能体自由组织。
- 可以嵌套，不能形成循环。
- 同一父节点下 Directory 名和 Flow 名不能重复。
- 只做组织，不是用户可感知的交互对象。
- 不设 `description`、`position`、`notes`。
- `InteractionFlowRoot` 允许直接挂 Flow，也允许挂 Directory。

## 9. 全局校验

> 校验规则里的「容器是独立对象」按 §5 的说明处理：容器是 InteractionElement 的 kind，校验作用于
> `kind` + `parent`，而不是独立对象类型。

### 9.1 空间与骨架

1. `InteractionRoot` 必须有且只有一个 `system` 和一个 `flow`。
2. `InteractionSystemRoot.parent` 是 `interaction`。
3. `InteractionFlowRoot.parent` 是 `interaction`。
4. 不存在 `InteractionSystemEntry`。
5. 不存在 `prompt` kind。

### 9.2 System

1. 每个 `RequirementSystem` 恰好对应一个 `InteractionSystem`。
2. `InteractionSystem.parent` 是 `interaction/system`。
3. `top_level` 必须包含所有 Page。
4. `top_level` 只允许 Page、Dialog、根 command、Mode。
5. `entry` 必须存在，且指向当前系统中的用户可感知交互对象。
6. `entry` 不要求是 `top_level`，但不能指向结构对象。
7. `InteractionSystem` 没有 `entries`、`entry_points`、`flows`。

### 9.3 容器

1. Page/Dialog 的 `children` 允许 Element 和 Panel。
2. Panel 的 `children` 允许 Element 和 Panel。
3. Menu/Notification/Tooltip 的 `children` 只允许 Element。
4. `children` 非空、无重复、有序。
5. Panel 的 parent 是 Page、Dialog 或 Panel；不能形成循环。
6. Menu/Notification 的 `host` 只能是 Page、Panel、Dialog。
7. Tooltip 的 `anchor` 必须是同一系统中的 Element。
8. Dialog 必须有 `modal` 布尔值；Dialog 是顶级对象。

### 9.4 CLI

1. command 的 qname 必须反映父子层级。
2. 子命令的 parent 是父 command。
3. 同一父命令下 `name` 不能重复。
4. 一个 command 最多出现在一个父命令的 `subcommands` 中。
5. `subcommands` 不能形成循环。
6. 根 command、Mode 的 parent 是 `InteractionSystem`。
7. 子命令不进入 `top_level`。
8. Mode.commands 只能列根 command；子命令隐式包含，不能显式列出。
9. 描述性文字使用完整命令路径，例如 `issue list`。

### 9.5 Flow

1. Flow 的 `name` 必须等于 `function` 的本地名。
2. Flow 的 qname 最后一段必须等于 `name`。
3. Flow 的 parent 必须是 `InteractionFlowRoot` 或 `InteractionFlowDirectory`。
4. 有用户可见交互的 RequirementFunction 恰好一个 Flow；没有的不建。
5. Flow 的 `function` 必须存在，并属于对应需求系统。
6. Flow 的 `elements` 至少一项，且至少包含一个 `InteractionElement`。
7. Flow 的 `elements` 不能是结构对象。
8. Flow 的 `elements` 必须列出用户实际交互的基本元素。
9. Flow 的 `description` 非空。
10. Directory 和 Flow 不能形成循环。
11. 同一父节点下 Directory 名和 Flow 名不能重复。
12. `interaction/flow` 下不能出现非 Flow/Directory 对象。

### 9.6 medium

- `ui` 系统：顶层只允许 Page、Dialog；不允许 command、Mode。
- `cli` 系统：顶层只允许根 command、Mode；不允许 Page、Dialog。
- 视觉容器和 UI Element 只允许出现在 `ui` 系统。
- CLI Element 只允许出现在 `cli` 系统。

## 10. 对象数量

> 这里的「13 种 Arche 对象类型 / 37 个用户可感知 kind」是 §5 旧模型下的计数。按定稿模型（7 种对象 +
> 元素 kind）计算对象类型数量时不要引用本节的 13。

Arche 对象类型：13 种。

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

用户可感知的交互对象 kind：37 种。

```text
视觉容器 6
Element kind 31（29 个 UI + command + mode）
```

Flow、FlowDirectory、SystemRoot、FlowRoot、Root 不是用户可感知的交互对象。

## 11. 当前假设和待确认

1. `top_level` 允许类型当前定为 Page、Dialog、根 command、Mode；是否还允许其他顶级对象，待确认。
2. `entry` 允许任何用户可感知交互对象，但排除 Flow、FlowDirectory、Root、System；如果允许指向 Flow，需要改。
3. Flow 的 `elements` “列出全部实际交互元素”是写作和评审规则；自动校验只能保证至少一个基本元素。
4. Mode 不支持只开放某个子命令；只能开放整个根 command。
5. qname 的段名（page/panel/element/command/mode）按本文示例；实现时可以统一调整，但层级关系不变。
6. 一个系统只有一个 `entry`；多入口场景不再结构化，由 Flow 描述。
7. Dialog 是顶级对象；如果以后要求 Dialog 挂 Page/Panel，需要改。
8. Flow Directory 自由命名，不设描述字段。

## 2026-11-28 修正：所有 UI 容器并入 InteractionElement

Page、Panel、Dialog、Menu、Notification、Tooltip 不再是独立 Arche 对象类型，
全部成为 `InteractionElement` 的 kind：

```text
page
panel
dialog
menu
notification
tooltip
```

因此：

- Arche 对象类型从 13 种减少到 7 种：
  ```text
  InteractionRoot
  InteractionSystemRoot
  InteractionFlowRoot
  InteractionSystem
  InteractionElement
  InteractionFlow
  InteractionFlowDirectory
  ```
- `InteractionElement` kind 从 31 种增加到 37 种：
  - 29 个基础 UI kind
  - 6 个界面容器 kind
  - command、mode
- `InteractionElement` 公共字段增加：
  ```text
  display_name: String   // page/panel/dialog 必填
  children: Vec<ObjectHash> // 只有容器 kind 使用
  ```
- `properties` 继续保存 kind 特有字段：
  - dialog：`modal`
  - tooltip：`anchor`
  - command：`parameters`、`subcommands`
  - mode：`prompt_text`、`commands`
- Page/Dialog 进入 `InteractionSystem.top_level`。
- Panel/Menu/Notification/Tooltip 的 parent 是宿主元素。
- Menu/Notification 的宿主必须是 page/panel/dialog。
- Tooltip 的 `anchor` 必须是同一系统中的 InteractionElement。
- Flow 的 `elements` 可以引用任意 InteractionElement；至少要有一个非容器的基础元素。
- `InteractionSystem.entry` 可以指向任意 InteractionElement。

## 2026-11-28 补充：InteractionElement 内部强类型

> **已被下一节取代**：本节描述的「`properties` 是 `InteractionElementProperties` 强类型结构」的内存模型
> 已被紧随其后的「每个 Element kind 一个独立 Rust 类型」（`common` + `data` 枚举）取代。两节不能同时
> 实现：前者把 49 个字段平铺进 `properties`，后者按 kind 拆分到具体 data 结构体、不再有 `properties`。
> 以 `common` + `data` 那一节为准；本节保留为讨论记录。

- `kind` 在内部是整数枚举 `InteractionElementKind`（`repr(u8)`，37 个值）。
- 对象二进制编码写 `u8` kind tag，不再写 SymbolHash。
- `properties` 在内部是 `InteractionElementProperties` 强类型结构，不再保存裸 JSON 字符串。
- 49 个字段全部有 Rust 类型：
  - `Option<String>`
  - `Option<bool>`
  - `Option<i64>` / `Option<u64>` / `Option<u32>`
  - `Vec<String>`
  - `Vec<CommandParameter>`
- `CommandParameter` 和 `CommandParameterKind` 也是强类型结构/枚举。
- JSON 只在对象编码和 CLI `--properties` 输入输出时使用。

## 2026-11-28 补充：每个 Element kind 一个独立 Rust 类型

```rust
pub struct InteractionElement {
    common: InteractionElementCommon,
    data: InteractionElementData,
}

pub enum InteractionElementData {
    Button(InteractionButtonData),
    Link(InteractionLinkData),
    ...
    Command(InteractionCommandData),
    Mode(InteractionModeData),
}
```

- 每个 kind 对应一个独立结构体，例如：
  - `InteractionButtonData { text }`
  - `InteractionTextInputData { label, placeholder, required, default, validation }`
  - `InteractionDialogData { modal }`
  - `InteractionCommandData { parameters, subcommands }`
- 公共字段放在 `InteractionElementCommon`：
  `qname`、`name`、`parent`、`display_name`、`position`、`notes`、`children`
- `InteractionElementKind` 仍是 `repr(u8)` 枚举，kind tag 作为对象编码的第一个字段之一。
- 每种 data 结构只包含该 kind 的字段；未知字段由 serde 拒绝。
- JSON 只在对象编码和 CLI `--properties` 输入输出时使用，内存中始终是具体 Rust 类型。
