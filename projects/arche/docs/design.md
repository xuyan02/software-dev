# Arche v2 设计

- 状态：设计定稿，实现中
- 日期：2026-11-23
- 工程：`projects/arche`
- 目标：在 v1 的功能基础上，重建对象模型、文档模型、需求空间和概念空间

## 1. 范围

v2 从头实现，不迁移 v1 数据。v1 实现已删除；Foundry 现在只使用 Arche。

v2 覆盖：

- 技术设计对象及其源码锚定；
- 技术文档作为对象内容，而不是独立文档树；
- 需求空间；
- 三种概念空间；
- 独立评论；
- 对象仓库、提交、分支、暂存、worktree；
- 本地、HTTP、SSH 传输；
- 搜索、校验、CLI；
- Foundry 设计空间页面、合并请求和评审；
- 设计写作技能和智能体提示。

v2 明确不做：

- 不迁移 v1 仓库；
- 不做字段级暂存；
- 不做独立文档树；
- 不做 `InnerClass` / `InnerStruct` / `InnerEnum` / `InnerInterface` 对象；
- 不做表格、引用块、图片段落（视觉稿不是段落图片，它用 `DocumentImage` 存在 `ui_mockups` 里，见 4.5）；
- 不做依赖证据和依赖理由字段；
- 不做文档锚点文件。

## 2. 核心决定

1. 所有设计对象都对应磁盘上的一个内容寻址文件。
2. 对象的 qname 和 name 都是 hash；落盘时不再回查符号表。
3. 文档是对象结构的投影，不是独立对象树。
4. 每个文档字段有固定目标类型，不允许字段自由指向任意文档对象。
5. `ObjectList` 是对象；`DocumentParagraphList` 是对象；列表都有顺序。
6. 评论不是对象的子对象；评论独立存在，通过 `target` 挂到目标对象。
7. 技术、需求、概念三个空间分开；名称前缀区分空间。
8. 技术对象使用 `Technical` 前缀；需求对象使用 `Requirement` 前缀；文档对象使用 `Document` 前缀；概念使用目录区分，不拆对象类型。
9. 需求空间使用显式对象树；交互是显式节点，UI 图是交互下的 HTML 内容，流程图是功能下的 Mermaid 内容。
10. 技术文档和需求文档都按字段类型校验，不再接受任意文档树。

## 3. 身份、名称和 qname

### 3.1 基本类型

```rust
pub struct Hash32([u8; 32]);
pub struct SymbolHash(Hash32);
pub struct ObjectHash(Hash32);
pub struct CommitHash(Hash32);
pub struct GitCommit(Hash32);
```

- `Hash32`：SHA-256 原始 32 字节；
- `SymbolHash`：名称、路径、依赖和语义链接使用的符号 hash；
- `ObjectHash`：对象记录 hash，由对象字段计算，不是记录字节的 hash；
- `CommitHash`：提交 hash；
- `GitCommit`：源码 Git commit，零表示无。

可选 hash 一律使用全零 hash 表示 `None`。全零 hash 永远不是合法内容值。所有 hash 类型（`SymbolHash`、`ObjectHash`、`Hash32`、`CommitHash`）自带可空语义，字段、参数和属性值都不再用 `Option<Hash>` 包装；判断是否为空用 `is_zero()`，清除值写 `ZERO`。

所有设计对象都有 `qname`、`name`。除 `Root` 外，所有对象都有 `parent`。字段顺序固定为 `qname`、`name`、`parent`（`Root` 无）、其余字段。下文结构示例中部分公共字段可能省略。

### 3.2 qname

每个对象都有：

```rust
pub qname: SymbolHash,
pub name: SymbolHash,
```

- `name` 是对象在父容器或字段下的本地名字；
- `qname` 是完整限定名；
- 同一个 `name` 可以出现在不同父对象、不同目录、不同空间中；
- qname 全局唯一；
- qname 和 name 都存 hash，不存拼接后的字符串。

qname 的生成规则：

| 情况 | qname |
|---|---|
| 命名子对象 | `<parent-qname>/<name>` |
| 字段容器（字段本身） | `<owner-qname>/<field>` |
| 无名对象（列表项、Part） | `<parent-qname>/<8 位随机 name>` |
| 方法 | `<parent-qname>/<prototype>`，`prototype` 是原型文本，原样保存 |

object hash 是类型 tag、对象版本、`qname`、`name`、`parent` 和其他字段的 SHA-256；引用位置直接使用字段中的 ObjectHash。object hash 是对象记录的键，不从记录字节推导。

无名对象在创建时可以传入 name；不传时生成 8 位十六进制随机 name。qname 为 `<parent-qname>/<name>`，不带字段前缀；方法见上表，用原型文本本身，没有 `#` 段。name 和 qname 不依赖对象内容，内容变化不会改变它们。不再使用 `.N` 顺序号，也不保存分配计数器。

示例：

```text
technical/.../class/Foo                        TechnicalClass
technical/.../class/Foo/responsibilities       DocumentList
technical/.../class/Foo/a1b2c3d4               DocumentText
technical/.../class/Foo/usage                  DocumentParagraphList
technical/.../class/Foo/e5f60718               DocumentTopic
technical/.../class/Foo/e5f60718/body          DocumentParagraphList
technical/.../class/Foo/e5f60718/body/9021abcd DocumentText
technical/.../class/Foo/33445566               DocumentTopic
```

列表项顺序仍由 `items` 的顺序决定。

### 3.3 根

```text
technical
requirement
concept
interaction
project
```

- `technical`：技术空间根（`TechnicalRoot`）；
- `requirement`：需求空间根（`RequirementRoot`）；
- `concept`：概念空间根（`ConceptDirectory`）；
- `interaction`：交互空间根（`InteractionRoot`）；
- `project`：项目空间根（`ProjectRoot`，项目文档 `project/document` 挂在它下面）。

全局根对象：

```text
root
```

`Root` 不属于技术空间，不加 `Technical` 前缀。它保存 `technical`、`requirement`、`concept`、`interaction` 四个空间根的对象 hash；`interaction` 是必填字段，缺失时 `arche commit` 以 `missing interaction root` 失败，`arche clone`/`arche open` 会给老仓库补上这个骨架。`project` 根不由 `Root` 引用，按 qname 直接定位。

## 4. 对象总表

### 4.1 技术对象

```text
TechnicalRoot
TechnicalSystem
TechnicalModule
TechnicalLayer
TechnicalDirectory
TechnicalFile
TechnicalNamespace
TechnicalClass
TechnicalStruct
TechnicalEnum
TechnicalInterface
TechnicalMethod
TechnicalFunction
TechnicalMixin
TechnicalPart
TechnicalVariable
TechnicalConstant
TechnicalMember
TechnicalProperty
TechnicalEnumValue
TechnicalArgument
TechnicalReturnValue
```

### 4.2 需求对象

```text
RequirementRoot
RequirementUser
RequirementStory
RequirementSystem
RequirementModule
RequirementFunction
```

### 4.3 概念对象

```text
ConceptDirectory
Concept
```

概念维度由目录区分：

```text
concept/domain/...
concept/requirement/...
concept/technical/...
```

### 4.4 共享结构对象

```text
ObjectList
Root
```

### 4.5 文档对象

```text
DocumentParagraphList
DocumentText
DocumentList
DocumentTopic
DocumentCode
DocumentMermaid
DocumentHtml
DocumentImage
```

`DocumentImage` 存 `media_type` 与 `data`（base64），只有 `image/png` 被接受。它是 `ui_mockups` 视觉稿的载体：`arche upload <qname> --field ui_mockups --file x.png` 写入，`arche check interaction` 要求每个 `ui_mockups` topic 都带一张 `DocumentImage`，`arche download` 按它取字节。

### 4.6 交互对象

```text
InteractionRoot
InteractionSystemRoot
InteractionSystem
InteractionElement
InteractionFlowRoot
InteractionFlowDirectory
InteractionFlow
```

- `interaction` 是 `InteractionRoot`，持有 `system` 与 `flow` 两个列表；
- `InteractionSystemRoot` 列出各系统；`InteractionSystem` 及其 page/panel/dialog/menu/notification/tooltip 容器与 `InteractionElement` 的 qname 规则见 `arche help objects` 与 `arche help interaction`；
- 流程图是独立的 `InteractionFlow` 对象（`interaction/flow/<name>`），`InteractionFlowDirectory` 是它的目录。

### 4.7 项目对象

```text
ProjectRoot
ProjectDocument
```

`project` 是 `ProjectRoot`，其 `document` 指向 `project/document`（`ProjectDocument`），项目文档正文是 `project/document/document` 这个 `DocumentParagraphList`。项目文档经 `goal_clarification` 写入、经合并请求合入。

对象类型总数：技术 22 种、需求 6 种、概念 2 种、共享 2 种、文档 8 种、交互 7 种、项目 2 种，共 **49 种**，全部是设计对象，与 `ObjectKind` 的变体一一对应。评论不是对象类型，见第 11 节。

## 5. 公共字段

### 5.1 源码对象公共字段

技术代码对象使用：

```rust
pub parent: SymbolHash,
pub namespace: SymbolHash,
pub file: SymbolHash,
pub module: SymbolHash,
pub source: SourceSpan,
pub explicit_dependencies: Vec<SymbolHash>,
pub implicit_dependencies: Vec<SymbolHash>,
```

- `parent` 用于内部类型、方法、Part 等；
- `namespace`、`file`、`module` 用于关联命名空间、文件和模块；
- 不再有 `Inner*` 类型，内部类型通过 `parent` 表达；
- `source` 是值类型，不是对象，也不是 SymbolHash：

```rust
pub struct SourcePath {
    pub path: SymbolHash,
}

pub struct SourceSpan {
    pub path: SymbolHash,
    pub start: u32,
    pub end: u32,
}
```

- `TechnicalDirectory`、`TechnicalFile` 使用 `SourcePath`；
- 代码类型和 Part 使用 `SourceSpan`；
- 依赖只存目标 qname，不存证据和理由；
- 字段指向另一个设计对象时保存对方的 `ObjectHash`；依赖、语义链接等按名字解析的引用保存对方 qname（`SymbolHash`）。

### 5.2 结构对象公共字段

```rust
pub name: SymbolHash,
pub members: ObjectHash,  // ObjectList
pub modules: ObjectHash,  // ObjectList
pub layers: ObjectHash,   // ObjectList
```

- `members`、`modules`、`layers` 都是 `ObjectList`；
- `ObjectList` 用 `parent` 存所有者，自己只有 `items`，不存字段名；
- 字段名由父对象 schema 决定，qname 为 `<owner>/<field>`。

同一类结构列表的字段名沿用实现：`TechnicalClass`、`TechnicalStruct` 叫 `method`（单数），
`TechnicalInterface`、`TechnicalMixin` 叫 `methods`（复数）；两者都是
`ObjectList<TechnicalMethod>`。它们是结构字段，由创建方法与结构归属维护，`--json` 不能写。

只有 `TechnicalSystem` 同时具备 `members`、`modules`、`layers` 三个结构列表。`TechnicalModule` 有 `members`、`dependencies`、`constants`、`variables`，没有 `modules`/`layers`；`TechnicalLayer` 有 `members`、`dependencies`、`position`。即模块和层都只能挂在技术系统下，不能互相嵌套。

### 5.3 ObjectList

```rust
pub struct ObjectList {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub items: Vec<ObjectHash>,
}
```

- 列表有顺序；
- 每个 item 按自身规则有 qname；
- item 可以是命名对象，也可以是随机 name 的无名对象；
- 列表本身是对象，有独立文件；
- `ObjectList` 不存字段名。

## 6. 技术对象

### 6.1 TechnicalRoot

```rust
pub struct TechnicalRoot {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub file: ObjectHash,       // ObjectList<TechnicalFile>
    pub directory: ObjectHash,  // ObjectList<TechnicalDirectory>
    pub namespace: ObjectHash,  // ObjectList<TechnicalNamespace>
    pub system: ObjectHash,     // ObjectList<TechnicalSystem>
}
```

### 6.2 Root

```rust
pub struct Root {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub source_commit: GitCommit,
    pub technical: ObjectHash,   // TechnicalRoot
    pub requirement: ObjectHash, // RequirementRoot
    pub concept: ObjectHash,     // ConceptDirectory
    pub interaction: ObjectHash, // InteractionRoot
}
```

`Root` 绑定源码 commit 和四个空间根的对象 hash（`interaction` 是必填字段）；评论通过独立评论列表引用，不属于任何目标对象。对象字段指向其他对象时保存对方的 `ObjectHash`，qname → object hash 的对应由提交中的快照保存。

### 6.3 TechnicalSystem / TechnicalModule / TechnicalLayer

```rust
pub struct TechnicalSystem {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,             // technical
    pub members: ObjectHash,     // ObjectList
    pub modules: ObjectHash,     // ObjectList
    pub layers: ObjectHash,      // ObjectList
    pub constants: ObjectHash,   // ObjectList
    pub variables: ObjectHash,   // ObjectList
    // 文档字段见 7.1
}

pub struct TechnicalModule {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,             // technical/<system>
    pub members: ObjectHash,
    pub dependencies: Vec<SymbolHash>,
    pub constants: ObjectHash,   // ObjectList
    pub variables: ObjectHash,   // ObjectList
    // 文档字段见 7.1
}

pub struct TechnicalLayer {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,             // technical/<system>
    pub members: ObjectHash,
    pub dependencies: Vec<SymbolHash>,
    pub position: ObjectHash,
}
```

- 只有 `TechnicalSystem` 能包含模块与层：`arche create technical-module --parent` 与
  `arche create technical-layer --parent` 只接受技术系统，其它父对象以
  `cannot contain a module` / `only a technical system can` 失败；
- 层不能嵌套层；
- 层的依赖由 `dependencies` 显式记录；
- 有层的系统，其代码成员可以 `arche structure assign` 归入层（被挂上去的成员必须是代码元素，模块不能挂进层）；
- 层顺序从 1 开始，同级唯一。

### 6.4 TechnicalDirectory / TechnicalFile / TechnicalNamespace

```rust
pub struct TechnicalDirectory {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub source: SourcePath,
    pub children: ObjectHash, // ObjectList
    pub position: ObjectHash,
}

pub struct TechnicalFile {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub source: SourcePath,
    pub entities: ObjectHash, // ObjectList
    pub position: ObjectHash,
}

pub struct TechnicalNamespace {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // namespace
    pub children: ObjectHash,  // 子 namespace ObjectList
    pub entities: ObjectHash,  // 直接元素 ObjectList
    pub constants: ObjectHash, // ObjectList
    pub variables: ObjectHash, // ObjectList
    pub position: ObjectHash,
}
```

属性系统里源码位置统一用一个 `source` 属性：

- `TechnicalDirectory`、`TechnicalFile` 用 `SourcePath`；
- 代码类型（Class、Struct、Enum、Interface、Method、Function、Mixin、Part）用 `SourceSpan`；
- `TechnicalNamespace` 没有 source。

### 6.5 TechnicalClass

```rust
pub struct TechnicalClass {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,

    pub superclass: SymbolHash,
    pub interfaces: Vec<SymbolHash>,
    pub mixins: Vec<SymbolHash>,
    pub explicit_dependencies: Vec<SymbolHash>,
    pub implicit_dependencies: Vec<SymbolHash>,

    pub method: ObjectHash,     // ObjectList
    pub types: ObjectHash, // ObjectList
    pub parts: ObjectHash,      // ObjectList
    pub constants: ObjectHash,  // ObjectList
    pub members: ObjectHash,    // ObjectList
    pub properties: ObjectHash, // ObjectList

    // 文档字段见 7.2
}
```

### 6.6 TechnicalStruct / TechnicalEnum

```rust
pub struct TechnicalStruct {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,
    pub dependencies: Vec<SymbolHash>,
    pub method: ObjectHash,
    pub types: ObjectHash,
    pub constants: ObjectHash, // ObjectList
    pub members: ObjectHash,   // ObjectList
    // 文档字段见 7.2
}

pub struct TechnicalEnum {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,
    pub dependencies: Vec<SymbolHash>,
    pub values: ObjectHash, // ObjectList
    // 文档字段见 7.2
}

pub struct TechnicalEnumValue {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // enum
    pub source: SourceSpan,
    pub position: ObjectHash,
}
```

枚举没有 `method`、`types`、`parts`；枚举值由 `TechnicalEnumValue` 表示，不记录依赖。

### 6.7 TechnicalInterface

```rust
pub struct TechnicalInterface {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,

    pub extends: SymbolHash,
    pub dependencies: Vec<SymbolHash>,

    pub methods: ObjectHash, // ObjectList

    // 文档字段见 7.2
}
```

### 6.8 TechnicalMethod / TechnicalFunction

```rust
pub struct TechnicalMethod {
    pub qname: SymbolHash,       // parent/<prototype>
    pub name: SymbolHash,        // prototype 原文
    pub parent: SymbolHash,      // class/interface/mixin
    pub source: SourceSpan,
    pub is_static: bool,
    pub is_async: bool,
    pub is_abstract: bool,
    pub is_const: bool,
    pub overrides: SymbolHash,
    pub explicit_dependencies: Vec<SymbolHash>,
    pub implicit_dependencies: Vec<SymbolHash>,
    pub arguments: ObjectHash,     // ObjectList of TechnicalArgument
    pub return_value: ObjectHash,  // TechnicalReturnValue
    // 文档字段见 7.2
}

pub struct TechnicalFunction {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,
    pub is_async: bool,
    pub explicit_dependencies: Vec<SymbolHash>,
    pub implicit_dependencies: Vec<SymbolHash>,
    pub arguments: ObjectHash,     // ObjectList of TechnicalArgument
    pub return_value: ObjectHash,  // TechnicalReturnValue
    // 文档字段见 7.2
}
```

方法没有 `signature` 和 `prototype` 字段。创建方法时用 `--prototype` 传入的文本原样构成 `name` 和 qname（没有 `#` 段，也没有规范化步骤），文本不保存；原型可以从 `arguments`、`return_value` 和修饰符重建。传入的原型文本不包含 `pub`、`public`、`private`、`protected`、`internal` 等可见性修饰符，但保留 `async`、`static` 等修饰符。签名变化就是新方法。

### 6.9 TechnicalMixin

```rust
pub struct TechnicalMixin {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub namespace: SymbolHash,
    pub file: SymbolHash,
    pub module: SymbolHash,
    pub source: SourceSpan,

    pub on: Vec<SymbolHash>,
    pub superclass: SymbolHash,
    pub interfaces: Vec<SymbolHash>,
    pub mixins: Vec<SymbolHash>,
    pub explicit_dependencies: Vec<SymbolHash>,
    pub implicit_dependencies: Vec<SymbolHash>,

    pub methods: ObjectHash,
    pub types: ObjectHash,

    // 文档字段见 7.2
}
```

### 6.10 TechnicalPart

```rust
pub struct TechnicalPart {
    pub qname: SymbolHash, // parent/<8 位随机 name>
    pub name: SymbolHash,
    pub parent: SymbolHash, // class
    pub source: SourceSpan, // 必须有行范围
    pub explicit_dependencies: Vec<SymbolHash>,
    pub implicit_dependencies: Vec<SymbolHash>,
    pub members: ObjectHash, // ObjectList
    pub methods: ObjectHash, // ObjectList
    pub types: ObjectHash,   // ObjectList
}
```

Part 不关联设计文档，不建文档字段。

### 6.11 TechnicalVariable / TechnicalConstant / TechnicalMember / TechnicalProperty

```rust
pub struct TechnicalVariable {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // system/module/namespace
    pub source: SourceSpan,
    pub ty: SymbolHash,
    pub position: ObjectHash,
}

pub struct TechnicalConstant {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // system/module/namespace/class/struct
    pub source: SourceSpan,
    pub ty: SymbolHash,
    pub position: ObjectHash,
}

pub struct TechnicalMember {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // class/struct
    pub source: SourceSpan,
    pub ty: SymbolHash,
    pub is_static: bool,
    pub is_const: bool,
    pub position: ObjectHash,
}

pub struct TechnicalProperty {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // class
    pub ty: SymbolHash,
    pub getter: SourceSpan,
    pub setter: SourceSpan,
    pub position: ObjectHash,
}
```

变量是不属于任何对象的全局变量，成员是类/结构体中的静态或非静态变量。这四类对象不记录依赖。属性没有独立 `source`，getter/setter 各自记录源码范围。

### 6.12 TechnicalArgument / TechnicalReturnValue

```rust
pub struct TechnicalArgument {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // method/function
    pub source: SourceSpan,
    pub ty: SymbolHash,
    pub position: ObjectHash,
}

pub struct TechnicalReturnValue {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // method/function
    pub source: SourceSpan,
    pub ty: SymbolHash,
    pub position: ObjectHash,
}
```

方法/函数通过 `arguments` 的 `ObjectList` 持有参数，通过 `return_value` 直接引用返回对象。参数和返回值不记录依赖。

## 7. 技术文档字段

文档字段有两种存储：多数是**内联数据**，直接存在对象记录里，不是对象、没有 hash、不进快照；少数是指向 `DocumentText` / `DocumentParagraphList` 对象的 `ObjectHash` 引用。`arche update --json`、`arche show --format json` 与 `arche help fields` 描述的都是这一套。

### 7.1 TechnicalSystem / TechnicalModule

| 字段 | 存储 |
|---|---|
| `position` | `DocumentText` 对象 |
| `responsibilities` / `non_responsibilities` / `features` / `non_features` / `invariants` / `constraints` / `design_principles` | 内联字符串列表（JSON 字符串数组） |
| `usage` / `design_points` | 内联 topic 列表（`[{"type":"topic","title":…,"body":[…]}]`） |

`TechnicalSystem` 另有 `external_dependencies`（内联字符串列表）；`TechnicalModule` 用 `dependencies: Vec<SymbolHash>` 表示模块依赖。

### 7.2 代码类型

TechnicalClass / TechnicalInterface / TechnicalMixin：

| 字段 | 存储 |
|---|---|
| `position` | `DocumentText` 对象 |
| `responsibilities` / `non_responsibilities` / `features` / `non_features` / `invariants` / `constraints` / `design_principles` | 内联字符串列表 |
| `usage` / `design_points` | 内联 topic 列表 |

TechnicalStruct：`position` 是 `DocumentText` 对象，`invariants` 是内联字符串列表。

TechnicalEnum / TechnicalEnumValue：只有 `position`（`DocumentText` 对象）。

TechnicalMethod / TechnicalFunction：`position` 是 `DocumentText` 对象，`usage` / `design_points` 是内联 topic 列表。

TechnicalLayer / TechnicalDirectory / TechnicalFile / TechnicalNamespace：只有 `position`（`DocumentText` 对象）。

不记录字段列表。Class、Struct、Enum 的字段信息不进入对象文档字段；字段由 `TechnicalMember`、`TechnicalProperty` 对象表示。

长正文仍是对象化的段落列表：`narrative`、项目文档正文（`project/document/document`）是 `DocumentParagraphList`，其项是第 8 节的文档块对象；`Concept.explanation` 则是内联段落列表（JSON 字符串数组），不是对象。

## 8. 文档内容模型

### 8.1 DocumentText

```rust
pub struct DocumentText {
    pub qname: SymbolHash,
    pub content: String,
}
```

`DocumentText` 是一个段落：内容不含回车/换行，内部没有格式差异。多段使用 `DocumentParagraphList`；代码、Mermaid、HTML 使用各自的块对象。

### 8.2 文本规则

- 一个 `DocumentText` 只对应一段；
- `content` 不允许包含 `\n` 或 `\r`；
- 不支持加粗、斜体、行内代码、链接、概念引用等行内格式；
- 需要在正文中提及其他概念时，直接写概念的 qname 文本。

### 8.3 DocumentList

```rust
pub struct DocumentList {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash, // qname 反向链接
    pub items: Vec<ObjectHash>,
}
```

列表项只存对象的 hash，不存对象本身；每项实际是什么 kind 在运行时解析，不在类型系统里约束。

### 8.4 DocumentTopic

```rust
pub struct DocumentTopic {
    pub qname: SymbolHash,
    pub title: String,
    pub body: ObjectHash, // DocumentParagraphList
}
```

`title` 同样是不含换行、无行内格式的一段文本。

### 8.5 DocumentParagraphList

```rust
pub struct DocumentParagraphList {
    pub qname: SymbolHash,
    pub items: Vec<ObjectHash>, // DocumentText | DocumentList | DocumentTopic | DocumentCode | DocumentMermaid | DocumentHtml
}
```

用于字段的段落序列、Topic 正文和用法示例正文。

### 8.6 DocumentCode / DocumentMermaid / DocumentHtml

```rust
pub struct DocumentCode {
    pub qname: SymbolHash,
    pub language: String,
    pub source: String,
}

pub struct DocumentMermaid {
    pub qname: SymbolHash,
    pub source: String,
}

pub struct DocumentHtml {
    pub qname: SymbolHash,
    pub source: String,
}
```

- Mermaid 只存源码，不存渲染结果；
- HTML 只存源码，渲染时使用无脚本沙箱 iframe，默认高度 360px，可滚动；
- HTML 禁止脚本、表单、顶层跳转和外部资源；图片使用 data URI；
- 流程图只允许 Mermaid，不再支持其他图表类型。

### 8.7 字段 schema

对象引用的字段目标类型：

```text
DocumentText
DocumentParagraphList
ObjectList
```

此外有三类内联文档字段，它们不是对象、没有 hash、不进快照，也不出现在本节的类型集合里：

```text
内联字符串列表（StringList）     JSON 字符串数组
内联 topic 列表（TopicList）     [{"type":"topic","title":…,"body":[…],"image":…}]
内联段落列表（ParagraphList）    JSON 字符串数组
```

- 字段类型不携带列表项约束，类型系统里没有泛型参数；
- 列表项的 kind 在运行时解析和校验：`DocumentParagraphList` 的项是 `DocumentText` / `DocumentList` / `DocumentTopic` / `DocumentCode` / `DocumentMermaid` / `DocumentHtml`，普通段落列表的项是 `DocumentTopic`，UI 段落列表的项是 `DocumentHtml`；
- `ObjectList`：设计对象的结构列表，不是文档内容；
- 内联 topic 的 `body` 是内联段落列表，`image` 指向 `DocumentImage`。

### 8.8 文档投影

技术对象的文档按以下顺序投影：

1. 对象名称；
2. schema 中声明的字段顺序；
3. 字段内容按 `DocumentParagraphList`、`DocumentList`、`DocumentTopic` 的顺序渲染；
4. 结构关系投影为只读段落：
   - 父类 / 父接口 -> `DocumentText`
   - 接口列表 -> `DocumentList`
   - 混入列表 -> `DocumentList`
   - 结构依赖 -> `DocumentList`
5. 评论从独立评论索引加载，不进入对象内容。

Markdown 和 JSON 都是投影，不是存储格式。

### 8.9 JSON 投影

`arche show --format json` 对文档字段输出的是块结构；内联字段按内联形状输出（`DocumentList` / `DocumentParagraphList` 只是输出里的块标签，不是存储对象）：

```json
{
  "qname": "technical/.../class/Foo",
  "kind": "TechnicalClass",
  "name": "Foo",
  "fields": {
    "position": {
      "type": "DocumentText",
      "content": [{"type": "text", "text": "认证服务。"}]
    },
    "responsibilities": {
      "type": "DocumentList",
      "items": [
        {"type": "text", "text": "签发和校验会话凭据。"}
      ]
    },
    "design_points": {
      "type": "DocumentParagraphList",
      "items": [
        {
          "type": "topic",
          "title": "状态",
          "body": {
            "type": "DocumentParagraphList",
            "items": [
              {"type": "DocumentText", "content": [{"type": "text", "text": "无状态。"}]}
            ]
          }
        }
      ]
    }
  }
}
```

`arche update --json` / `arche create --json` 接收的输入形状由 `arche help fields` 给出：内联字符串列表写 `["第一项","第二项"]`，内联 topic 列表写 `[{"type":"topic","title":"标题","body":["第一段"]}]`，`type` 不能省略；内联段落列表写 `["第一段","第二段"]`。对象引用的字段（`position`、`narrative`、`document`）收 `{"type":"DocumentText","content":[{"type":"text","text":"…"}]}` 这类块结构，块里必须有 `text`/`content`，否则以 `document block has no text` 失败；带 `{"hash": …}` 的条目任何入口都不接受。

导入时按字段路径和 schema 校验；不能把一个 `DocumentParagraphList` 写进 `position`，也不能把一个内联字符串数组写进 `narrative`。

### 8.10 Markdown 投影

- 对象标题：`# <name>`；
- 字段标题：`## <字段名>`；
- Topic：标题级别递增；
- Text：普通段落；
- List：`- item` 或 `1. item`；
- Code：围栏代码块，保留 language；
- Mermaid：` ```mermaid `；
- Html：` ```html ` 或直接沙箱预览；
- 评论不输出。

## 9. 需求空间

### 9.1 层级

```text
RequirementRoot
├─ user: ObjectList
├─ story: ObjectList
└─ system: ObjectList
   └─ modules: ObjectList
      └─ functions: ObjectList
```

```rust
pub struct RequirementRoot {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub user: ObjectHash,   // ObjectList
    pub story: ObjectHash,  // ObjectList
    pub system: ObjectHash, // ObjectList
}
```

需求系统和技术系统是不同对象；需求模块和技术模块是不同对象；需求功能和技术功能是不同对象。

### 9.2 RequirementUser

格式版本为 3。需求用户是为了产品设计研究而设定的假想使用者（persona），不是
真实人物，也不是系统账号；禁止使用真实人物的姓名、年龄、身份或其他可识别信息。
`name` 由智能体按用户角色命名，例如 `project-sponsor`、`warehouse-admin`，不再是
随机 key；qname 为 `requirement/user/<name>`。`display_name` 保存假想角色的姓名
或代称，不是角色描述，也不得指向真实人物；角色、职位写 `occupation`。

| 字段 | 目标类型 |
|---|---|
| `display_name` | `String` |
| `age` | `String` |
| `occupation` | `String` |
| `situations` | `DocumentList` |
| `hobbies` | `DocumentList` |
| `needs` | `DocumentList` |
| `priority` | `u8` |
| `stories` | `Vec<SymbolHash>`，关联故事 qname 列表 |

用户划分遵循两条原则：产品中角色不同的人是不同用户；同一角色下因偏好或状况不同
而产生对产品有意义的差异化行为的人，也是不同用户。每一种用户类型设计一个用户，
根据类型特征设计人物，并按产品定位为每个用户标定 `priority`（`core`、`primary`、
`secondary`、`peripheral`）。`priority` 底层存为 `u8`：1 `core`、2 `primary`、
3 `secondary`、4 `peripheral`；命令层和展示层使用名称，也接受中文标签（核心用户、
主要用户、次要用户、边缘用户）；数字只用于向后兼容，不属于文档化接口。

优先级用于指导故事和交互设计：核心用户的需求优先满足，核心用户的操作路径尽量短。

每条 `needs` 必须被该用户参与的一组故事完备覆盖，而不是只被一个故事覆盖；故事
集合要解决需求前、进行中和完成后的各种问题并形成闭环。

用户字段的完整写作规则见 `projects/arche/help/requirement-user.md`
（`arche help requirement-user`）。

### 9.3 RequirementStory

对象名称是故事名称。格式版本为 4。

| 字段 | 目标类型 | 说明 |
|---|---|---|
| `display_name` | `String` | 用户可见的故事名称 |
| `protagonist` | `SymbolHash` | 主角，必须是 RequirementUser |
| `supporters` | `Vec<SymbolHash>` | 辅助用户 qname；不含主角 |
| `preconditions` | `DocumentList` | 前置条件 |
| `frequency` | `u8` | 频率 |
| `narrative` | `DocumentParagraphList` | 故事详情，完整情节和用户旅程，普通段落而不是 topic |
| `functions` | `Vec<SymbolHash>` | 故事中出现过的所有功能 qname |
| `requirement` | `DocumentList` | 每一项写满足主角的什么需求 |

`narrative` 必须按时间顺序写清主角如何用一系列功能完成旅程、其他用户如何配合、
每一步的结果；每个与系统交互的动作都必须对应 `functions` 中的功能；电话、会议、
手工交接等线下活动也要写，但不列功能；故事必须涵盖满足需求的全部过程，从触发、
正常路径、结果确认到异常处理和恢复；`functions` 必须覆盖旅程里用到的全部系统
功能。`protagonist`、`supporters`、`functions` 分别用 `--protagonist`、
`--supporter`、`--function` 写入。

主角和辅助用户按故事判定，不按用户本身固定。例如“发送快递”里快递员是主角，
仓库管理员是辅助用户；“管理仓库货物”里角色翻转，仓库管理员是主角，快递员是
辅助用户。故事的目的是满足主角的需求，辅助用户只帮助主角完成旅程。

`frequency` 是主角经历本故事的频繁程度，不是所有用户或辅助用户的平均频率。
底层存为 `u8`：1 `always`、2 `often`、3 `sometimes`、4 `rarely`；命令层和
展示层使用名称。

一条用户需求通常由一组故事共同满足，而不是一个故事对应一条需求。覆盖同一需求的
故事集合必须形成闭环，覆盖正常路径、需求前问题、进行中问题和完成后问题，并为每个
问题写出结果和恢复方式。例如“购物”需求需要“购买商品”“浏览商品/与卖家沟通”
“预购/缺货登记”“退货/退款”等故事联合覆盖，“购买商品”单独不能满足“购物”
需求。

### 9.4 RequirementSystem

格式版本为 3。需求系统是用户能够单独感知、识别和使用的一个应用。系统边界由用户
是否把它当成独立应用决定，不由代码仓库、部署单元、服务拆分或技术架构决定。同一
产品以用户可区分的不同形态出现时（例如手机应用和网页版），应分别建模为需求系统。
`name` 是 qname 的本地 key，`display_name` 是用户可见的系统名称。

| 字段 | 目标类型 |
|---|---|
| `display_name` | `String` |
| `position` | `DocumentText` |
| `app_form` | `DocumentText` |
| `users` | `Vec<SymbolHash>`，RequirementUser qname 列表 |

v1/v2 的 `covered_users`、`closed_loop_goal`、`relationships`、`boundary` 在读取
时被消费并丢弃；v3 不再包含这些字段。当前 `arche check` 暂不校验对象哈希。

结构字段：

```rust
pub modules: ObjectHash, // ObjectList
```

### 9.5 RequirementModule

格式版本为 2。围绕一个需求概念的一组功能，完成与该概念相关的功能闭环，例如
“账户管理”。`name` 是 qname 的本地 key，`display_name` 是用户可见的模块名称。
名称和 `position` 都具有概括性，不列举模块内的具体功能。

| 字段 | 目标类型 |
|---|---|
| `display_name` | `String` |
| `position` | `DocumentText` |
| `functions` | `ObjectList` |

v1 的 `core_concept`、`included_concepts`、`concept_relations`、`boundary` 在
读取时被消费并丢弃。

### 9.6 RequirementFunction

格式版本为 7。功能是系统能力的最基本单位；每执行一次功能，形成一次完整的用户与
系统之间的信息流动。按发起者和流向分为四类：

- 操作：用户发起，用户 → 系统；
- 动作：系统发起，系统 → 系统；
- 展示：用户发起，系统 → 用户；
- 通知：系统发起，系统 → 用户。

判断依据：独立产生信息流动（用户可感知的状态改变或信息展示），且不可再拆分成
更小的功能。`name` 是 qname 的本地 key，`display_name` 是用户可见的功能名称。

| 字段 | 目标类型 |
|---|---|
| `display_name` | `String` |
| `type` | `u8` |
| `position` | `DocumentText` |
| `preconditions` | `DocumentList` |
| `inputs` | `DocumentList` |
| `outputs` | `DocumentList` |
| `effects` | `DocumentList` |

- `type` 底层存为 `u8`：1 操作、2 动作、3 展示、4 通知；命令层和展示层使用
  `operation`、`action`、`display`、`notification`；
- `position` 用一句简短的话描述功能作用，例如“创建一个新订单”；
- `preconditions` 是列表：操作和展示写系统执行前必须满足的条件，动作和通知写
  触发条件；没有前置条件时省略；
- `inputs` 是列表：操作和展示写用户需要填写的信息；动作和通知必须为空；没有
  输入信息时省略；
- `outputs` 是列表：操作写完成后的用户反馈，展示和通知写用户看到的信息；
  动作必须为空；
- `effects` 是列表：操作和动作写导致的系统状态改变；展示和通知必须为空。

## 10. 概念空间

### 10.1 目录

```text
concept/domain/...
concept/requirement/...
concept/technical/...
```

三个顶层目录固定：

- `domain`：现实中存在、被公认的事物；
- `requirement`：为了描述产品需求而发明的概念；
- `technical`：为了实现而发明的概念。

```rust
pub struct ConceptDirectory {
    pub qname: SymbolHash,
    pub name: SymbolHash,
    pub parent: SymbolHash,
    pub directories: ObjectHash, // ObjectList<ConceptDirectory>
    pub concepts: ObjectHash,    // ObjectList<Concept>
}
```

`concept` 根本身也是一个 `ConceptDirectory`；`domain`、`requirement`、`technical` 是它下面三个固定目录。

同一个概念名可以在三个目录中同时存在：

```text
concept/domain/agent
concept/requirement/agent
concept/technical/agent
```

它们是三个独立对象，不是别名或继承关系。

### 10.2 Concept

```rust
pub struct Concept {
    pub qname: SymbolHash,
    pub name: SymbolHash,        // qname 的本地 key
    pub parent: SymbolHash,      // ConceptDirectory qname
    pub display_name: String,    // 如“智能体”
    pub explanation: ParagraphList, // 内联段落列表，不是文档对象引用
}
```

- 概念维度由 qname 目录决定；
- 同一目录内名称受控；不同目录允许同名；
- `explanation` 是内联的段落列表（`ParagraphList`），不是一个单独的文档对象；
  `arche concept create --explanation` 只接受一个字符串，存成**单段**；
- `Concept` 只有 `display_name` 与 `explanation` 两个属性，没有 `relations` 字段；
- 不建独立的概念关系对象，也不存结构化的跨维度链接。

### 10.3 与其他概念的关系

概念之间的关系只用文字表达，写在 `explanation` 的段落里：

- 需要对比、举例或引用其他概念时，直接在文字中写概念 qname，不建立额外的链接对象；
- 没有 `concept/<dir>/<key>/relations` 这个文档对象，也没有 `DocumentList` 承载关系；
  `arche show concept/.../relations` 找不到对象，`arche update ... --json '{"relations": ...}'`
  以「不能从 JSON 设置」失败。

## 11. 评论

评论不是设计对象，不进入对象图、提交、快照、refs 或属性系统，也不做内容寻址和版本控制。评论正文直接存在评论记录里，不是单独的文档对象。

### 11.1 存储

评论存放在 `<workspace>/.arche/comments`，独立于 `objects/`、`commits/`、`refs/`：

```text
CMT1
version: u8 = 6
count: u32
record:
  id: u64
  branch: text          // 评论所在分支
  target: text          // 被评论对象的 qname
  body: text            // 纯文本
  conclusion: text      // 解决时填写，未解决为空
  resolved_by: text     // 填写结论的智能体
  resolved: u8
  created_by: text
  created_at: i64
  updated_at: i64
  deleted: u8           // clear 后保留的删除标记
  updated_by: text      // 写下 updated_at 那份状态的智能体
```

- `version` 是写出这份文件时用的记录布局：本版本写 6，读取接受 3 到 6。升级到 6 只多了一个
  `updated_by` 字段，所以旧版本（尤其是上一个发布写出的 5，现在每个工作区和 clone 里的
  `.arche/comments` 都是它）必须继续可读——注释表由最后写下一条评论的那个版本写出，升级后第一次
  `push`/`fetch` 就要读它，读失败会连带所有写入失败（`update` 的前置也是读）。可读范围按
  「最旧可读版本 .. 当前版本」判断，不是逐版本列举，这样下一次抬高版本不会漏掉中间某个版本；
- `id` 在一个评论存储内唯一，push/fetch 时由服务端解决跨工作区冲突；
- resolve 时必须提供非空的 `conclusion` 和 `resolved_by`；
- 每次新增或修改都原子重写整个文件，并且整个「读 → 改 → 写」在 `.arche/comments.lock`
  的排他锁内完成：否则两个并发的加注释/解决/import 都从同一份内容算出新表，后落盘的会丢掉
  前一个刚加的评论，也会把同一个 `next_id` 发给两条评论（同一 id 的两条评论里 `resolve` 只能
  找到一条）。读（`list` / `export`）不取锁：原子发布保证读到的是完整的一份；
- 评论按分支记录；push 上传整个评论存储，服务端合并后返回权威 id，fetch/clone 拉取并合并远端评论；评论仍不属于提交或对象图；
- 合并对每条评论只有一个判据：两边都有的评论取**后写入的那份状态**。每条命令（新增、resolve、
  clear）都会写一个新的 `updated_at`，合并比较它；`add` / `resolve` / `clear` 是唯一会改评论的
  命令，所以「哪份更新」不是调用方（fetch / pull / push 回写）决定的，而是这份时间戳决定的。
  只让远端整条覆盖本地，会在评审中途的 `fetch`（`agent-runtime` 每个阶段准备都会跑）把尚未
  push 的 resolve/clear 与结论换回旧状态；只让本地整条保留，则别的 workspace 已经写下的
  resolve/clear 永远进不来，本地把已关闭的评论当成未解决再评一遍，并把对方写的结论覆盖掉；
- `resolved` 是单向的（没有命令取消解决），所以合并后只要任一侧写过，这个状态就一定留下：
  另一侧那份整体更新也不会把已解决的评论改回未解决；
- `deleted` 不是单向的：它和结论、`resolved_by` 一样取后写入的那份，`arche comment restore <id>`
  就是一次更新的写入（时间戳严格大于 tombstone，见下），因此一次误 `clear`（本地的、或别的
  workspace 合并进来的）可以被更新的写入撤销，而不是永久抹掉一条评审意见。唯一例外是时间戳
  相同：秒级时间戳下两个 workspace 可能在同一秒写入，而丢掉 tombstone 是看不出来的（被清掉的
  评论会重新出现在 `list` 里），所以平手时保留 tombstone；
- `updated_at` 来自另一端，按「对某个时间的声明」读取而不是按「决定未来的数字」读取：早于
  epoch 的戳被夹到 epoch，早于 `created_at` 的戳被夹到 `created_at`（更新的写入不会早于它
  所写的那条评论的创建），超前本地时钟超过 `MAX_CLOCK_SKEW`（5 分钟）的戳夹到该边界，所以一个
  写坏时钟或用 `i64::MAX` 拼出来的副本可以赢过几分钟，不能永远赢过所有后续写入；
- 下界只在 `created_at` 本身是「可能发生过的时间」时生效（`created_at <= 读时钟 + MAX_CLOCK_SKEW`）。
  `created_at` 超过天花板时它仍是记录的身份字段（原样保留），但不能当下界：以下界身份去 floor 会
  让每次读取都把 `updated_at` 抬成「那次读时钟 + 5 分钟」，这个字段于是不再回答「哪一份后写入」，
  别的副本后写的结论 / clear / restore 永远赢不了合并，落盘也修不回来（下一次读取又抬到新的天花板）。
  这种记录的下界退回 epoch，与其它戳一样；
- 只有决定合并新旧的那个 `updated_at` 按读到的时刻夹：`created_at` 是评论 identity 的一部分
  （`CommentIdentity`：分支 + 目标 + 正文 + 作者 + `created_at`），identity 必须由内容决定，
  否则同一份内容每次读出来都是另一条评论——两条副本按 identity 配不上对，合并就把它当作只在对端
  存在的新评论再加一条，每同步一轮评论表多一份。因此 `created_at` 只保留与读取时刻无关的
  epoch 下界；
- 每条记录的 `updated_by` 是写下 `updated_at` 那份状态的智能体，合并时随胜出的那份一起走：
  合并结果因此可以归因到写它的智能体（谁 resolve、谁 clear、谁 restore），而不是只看到一个
  无法追溯的状态；
- 合并结果与磁盘内容相同就不写：没有变更的 `fetch`（`agent-runtime` 每个阶段准备都会跑）不取
  `.arche/comments.lock` 的排他锁、不 encode/fsync/rename，只读检出上的 `import` 也不会因为
  要写而失败；有变更时才进入「读 → 改 → 写」；
- 合并同时用于 push 回答的回写：回答是客户端导出那一刻的服务端快照，在这之后本地写下的
  resolve/clear 不在里面，整表替换会让它同时从服务端和本地消失；合并则把本地更新的状态留在
  本地，随下一次 push 上传；
- `clear` 把评论标记为 deleted 而不是物理删除，删除标记随 push/fetch 同步，合并请求门禁看到的是未删除评论数；`restore` 是它的反向命令，写一份更新的状态，随下一次 push 同步；
- 被清空的评论（tombstone）只在 `comment list --cleared` 里出现，不再出现在普通 `list` 里，
  这样 `restore` 需要的 id 有来源：别的 workspace 清空、经 fetch/pull 合并进来的评论，本工作区
  从未打印过它，只有从 tombstone 本身才能读到 id。列表还打印写当前状态的人（`cleared by <agent>`
  或 `last written by <agent>`），所以「这条评论是谁清的/谁改的」不再是只能从合并规则推断的信息。

### 11.2 规则

- 评论不是目标对象的子对象，目标对象也不存评论字段；
- 评论通过 `target` 的 qname 挂在任意设计对象上；`comment list <target> --subtree` 返回目标本身、其所有子孙对象以及目标字段/锚点上的评论；
- 修改评论不改变目标对象，也不产生新的对象版本；
- 评论不参与 `check` 的对象图校验，孤儿评论由评论自己的检查处理；
- 设计 diff 默认不比较评论；评论使用独立命令查看和更新。

可评论目标示例：

```text
TechnicalClass
TechnicalClass/position
TechnicalClass/responsibilities#a1b2c3d4
TechnicalClass/usage#e5f60718
```

## 12. 存储格式

### 12.1 布局

```text
<workspace>/.arche/
  config                    # remote= / source= 以及对象格式（`Repository::open` 读它）
  HEAD
  index
  worktree
  refs/
    heads/<branch>
    remotes/origin/<branch>
  source.git/               # 源码仓库的 Git 缓存（`source` 是它迁移前的旧名）
  objects/<aa>/<bb>/<object-hash>
  symbols/<aa>/<bb>/<symbol-hash>
  commits/<aa>/<bb>/<commit-hash>
  packs/<pack-sha256>.pack
  comments                  # 独立评论存储，按分支记录并随 push/fetch 同步
  comments.lock             # 评论存储「读 → 改 → 写」的写者锁
  records.version           # 记录集版本：24 字节 = 记录集标识 8 + 变更计数 8 + 正在改动它的操作数 8
  records.lock              # 版本文件「读这三个数 → 写这三个数」这一步的写者锁
  records.leases/           # 正在改动记录集的操作，一个操作一个租约文件（独占 OS 锁；名字在拿到锁之后
                            # 才出现）。它只用来判断版本里的操作数是不是被 kill 的操作留下的
  remotes.lock              # 远端分支集「读清单 → 写 refs/remotes」这一步的传输锁
  incoming/                 # 服务端 quarantine
  tmp/                      # 临时目录（每次 `Repository::open` 会清一次残留）
  tmp/about
  init.lock                 # 初始化认领的租约，只在建立过程中存在
  clone.lock                # clone 的租约，覆盖整个 clone（传输、补齐、指向、导入）；clone 结束、
                            # 或目录被其它命令接管时取下
```

`repo.toml` 与 `source-head` 不属于这个布局：源码 URL 存在 `.arche/config` 的 `source=`，源码
commit 存在 `Root.source_commit`（由 `arche source checkout/sync` 读写），源码 HEAD 用
`git -C <source worktree> rev-parse HEAD` 取。备份或排障时按这三处读，不要找那两个文件。

- 不设 `docs/`：文档内容全部是对象；
- `objects/` 存 DSO2 记录；
- `symbols/` 存纯文本符号；
- `commits/` 存 CMT2 提交；
- `packs/` 存 PAK2 pack；
- `tmp/` 只用于临时写入和原子 rename；写入者持有该临时文件的 OS 锁直到发布或放弃，
  所以打开仓库和 `arche gc` 都会回收被 kill 的写者留下的临时文件（没有持有者的文件），
  与 `incoming/` 的租约是同一个判据；打开仓库时的这次回收是尽力而为（只读检出、
  只读挂载的镜像也要能打开），失败由 `arche gc` 报出。`tmp/leases.lock` 是发布与回收租约
  名字的那把锁（见下），不是临时文件，扫描只认 `write-*.tmp`；租约发布用的临时文件也按这个
  名字建（`util::lock_temporary`），所以被 kill 在「建好临时文件、还没 rename 成名字」之间的
  发布者留下的一样会被回收；
- `incoming/` 只用于服务端上传隔离；
- `init.lock` 是初始化认领的租约：`.arche` 建立期间由建立它的进程持有 OS 锁，`bootstrap`（提交 +
  两张表）完成之后删除。
  「租约空闲（内核随进程释放）」且「目录不是建成的仓库（head ref、`index`、`worktree` 三者不全）」
  的 `.arche` 因此可以判定为被 kill 的初始化留下的半成品——不论 kill 落在建立过程的哪一步，
  包括 `bootstrap` 已经写出提交、两张表还没发布的那一段：
  `arche init` / `arche clone` 会把它填完，`Repository::open` 把它报成「未完成的初始化」而不是
  读成空仓库、或在从未写出的 head 上报错。
- 判据用租约而不是只看「目录里有什么」，是因为 `bootstrap` 先写提交再写两张表：只看 head 会把
  「提交已写、表未发布」的残留当成仓库，于是重跑仍被 `already exists` 挡回，而缺表按空表读，
  用户看到的是一个空仓库。租约只在整个建立过程结束时才删除，所以它才是「这次初始化没走完」的
  落盘证据。
- 反过来，**损坏的**仓库不会被当成残留：建成的仓库已经取下了租约，此后丢了 head ref 或丢了表
  都仍然没有租约，只按仓库处理（初始化不会去填——填了就是拿它的历史做代价）；目录里什么都没有
  又没有租约时没有历史可丢，仍然允许重跑填完。
- 认领在写任何东西之前先只看目录：已经存在的仓库回 `already exists`，即使它不可写（只读检出、
  只读挂载的镜像）也不会去开 `init.lock`。
- `clone.lock` 是 clone 自己的租约（`CloneLease`），从建立过程发布任何东西之前取到，到整个
  clone 结束才取下：`init.lock` 只覆盖「建立」，而 clone 的传输、分支补齐、ref 指向、评论导入
  都发生在 `bootstrap` 已经发布仓库之后，那一段才是 clone 里最长、最容易被 kill 的部分，而它
  留下的目录是 `Occupancy::Repository`（head ref、`index`、`worktree` 俱全）且没有 `init.lock`，
  与一个建成的 clone 在磁盘上完全一样。所以 clone 用这份租约回答那个目录自己回答不了的问题：
  仍持有它的 clone 还在跑（并发的重跑回 `already exists`、什么都不删）；它空闲而租约文件里没有
  `finished` 就是被 kill 的 clone 的残留，重跑把它连同目录一起收回再重建；clone 成功时删除租约
  （只有删不掉时才把 `finished` 写进留下的文件），所以「删除失败留下的租约」也不会被读成残留。
  两种答案都是关于 clone 的，而不是关于仓库的：不论哪一种，那个仓库都能正常 `open`，这正是目录
  本身说不出答案的原因。
- 因为 `clone.lock` 回答的是「那次 clone 走没走完」，而不是「这个仓库是不是没人要」，所以它只
  在那个 clone 还是目录的唯一主人时成立：目录一旦被接管，标记就被取下——`arche init` 填完被 kill
  的 clone 的认领、任何命令 `open` 仓库（`arche fetch` / `arche pull` / `arche commit push` /
  `arche status` / `gc`）都会取下一个没人持有的 `clone.lock`（`forget_clone_leftover`，尽力而为，
  只读仓库也能打开）。否则一次被 kill 的 clone 留下的标记会跨越之后所有正常使用，把
  「`arche clone` 指向该目录」变成「删掉这个仓库」——本地分支、未 push 的提交、index 与 worktree
  一起静默消失，而 CLI 的目标目录默认就是 `.`。反过来，仍被 clone 持有的租约不会被取下，新 clone
  拿到的租约也从「不声称自己完成」开始（被接管的一律清空），所以「被 kill」与「已完成」两种答案
  始终只有一个含义。
- `init.lock` 与 `clone.lock` 都是真正的租约，名字的发布和 `incoming/`、`records.leases/` 走同一步
  （`util::take_lock_file`）：文件在 `tmp/` 下建好、锁上，再 rename 成名字。成立的只有一条不变量——
  「名字出现的那一刻锁已经在它上面」，不存在「文件已建、锁还没加上」的窗口。它推出来的不是「名字在
  ⇒ 持有者还在」：持有者被 kill 之后内核只释放锁、不删文件，名字留在磁盘上，所以「名字在、没人持有」
  只可能是持有者已经不在，永远不会被读成「taker 正处在建名与加锁之间」；主动收尾的持有者则自己取下
  名字（`Lease::drop`、`CloneLease::finish`）。本节与 `incoming/`、`records.leases/` 的判据都建立在
  这个含义上——`Lease::state` 的 `Free`、`clone_leftover`、`occupancy`、`maintenance::sweep`。
  反过来，一个先建名、后加锁的发布者会让第二个初始化在一个刚 `create_dir` 出来、`init.lock` 还空着的
  认领上拿到租约，而 `clone_leftover` 会把一个仍在建立中的 clone 的 `clone.lock` 读成「被 kill 的
  clone」，让 `clone_claiming` 删掉一个活着的 clone 正在写的 `.arche`。
- 回收一个 `.arche`（被 kill 的 clone 的残留、失败 clone 的收尾、失败初始化的收尾）不是就地
  `remove_dir_all`：先把整个目录 rename 成它所在目录下的一个名字
  `<workspace>/.arche-taken-back-<pid>-<n>`，再删那一份（`lifecycle::removal::take_the_directory_away`）。
  rename 是一步，所以 `.arche` 在磁盘上要么完整、要么不存在；删到一半被 kill（一次真实 `.arche` 的
  `objects/` 是数千文件，删除耗时以秒计，而 SIGKILL / 容器停止 / agentd 空闲 kill 是本设计认定的常态）
  留下的是 `<workspace>` 下的一个名字，由下一次 `arche init` / `arche clone`（`Initialisation::claim`）
  或打开仓库（`Repository::open`，在它看 `.arche` 之前——被 kill 的删除留下的正是「没有 `.arche`、
  旁边有一个这样的名字」，先拒绝这个 root 的入口永远走不到回收）时的 `sweep_taken_back` 回收，所以重跑
  仍能填完。就地删除会让 `.arche` 在整段删除期间处于「`init.lock` 已被删掉、head ref 还在」的中间态——
  那正是 `Occupancy::Damaged`：`Repository::open` 把它当仓库打开，`arche init` / `arche clone` 回
  `already exists`，除手工 `rm -rf .arche` 外没有入口能修回来。删除本身仍在目录的 use（独占）下进行
  （`UseOfADirectory`）：rename 会把目录从正在使用它的命令、正在填它的初始化的脚下拿走，所以这类进程在
  删除期间一个都不能有。
- 这份名字放在 `<workspace>` 里、而不是放在删除自己建出来的一个目录（如 `.arche-taken-back/`）里，是
  rename 的 `NotFound` 只有一个含义的前提：删除期间第二个成因只能是「被移入的那个目录被别的命令收掉了」，
  而那样的目录在「刚建出来、还没移进去」时正好是空的，`sweep_taken_back` 把它收掉就让「树还在」的搬移
  答出与「树已不在」相同的 `NotFound`——一次什么都没搬的删除会告诉调用方「已清空」，残留被留在盘上却被
  报告成已删除。`<workspace>` 没有这个窗口：`.arche` 在它里面，`rmdir` 只能删空目录，所以 `.arche` 还在
  时它一定还在，`NotFound` 只剩「树已经不在了」这一个答案，其间没有任何锁、重试或时序假设；反过来，搬不
  动的树是错误——调用方按「什么都没删」处理（残留仍可被重跑填充），绝不会被回答成「已清空」。
- 名字落在 `<workspace>` 里，意味着「名字」不能是删除权限的来源：workspace 里什么都可以叫这个名字（人建的
  目录、别处的脚本/工具建的、测试夹具、检出里本来就有的目录）。所以回收一份的判据是两件事一起
  （`sweep_taken_back`）：名字是删除给出的形状（`.arche-taken-back-<pid>-<n>`，`a_removal_gave_this_name`），
  **并且**树里带着删除在移动它之前写下的标记（`.arche-taken-away`，`TAKEN_BACK_MARK`，内容是本工具自己的
  说明）。两条都成立，那一份才是「本工具已经决定要销毁的树」，才被 `remove_dir_all`；其余一律不动，符号链接
  也不算树（`rmdir`/`remove_dir_all` 不跟随，判据里也按条目自身看）。标记写在移动之前而不是之后：写在之后，
  被 kill 在「移走、还没标记」之间会留下一个永远没人收的垃圾树；写在之前，被 kill 在「标记写完、还没移走」
  之间留下的是完整、只多一个名字的 `.arche`，下一次删除重新标记它，删除不发生时则把标记取回（树保持原样）。
  反过来，删除要用的名字已经被别人占着（不是本工具标记过的树）时，删除改用下一个名字
  （`a_name_no_tree_is_standing_on`），绝不为腾名字而毁掉它。

### 12.2 DSO2

- 所有对象使用 canonical 二进制编码；
- 小端整数；
- hash 固定 32 字节；
- 可选 hash 全零表示 None；
- 集合排序、去重；
- 列表使用 `u32 count`；
- 文本使用 `u32 byte_len || UTF-8`；
- 除 schema 字段外不存可推导字段；
- loose 对象文件为 magic、版本号、类型 tag、qname、name、parent（Root 除外）、对象字段；当前版本为 1；
- magic 属于 loose Store 的文件封装，pack 不在每个对象前重复 magic；
- object hash 由类型 tag、版本号和对象字段计算，是记录存储键；
- qname、name 都是 `SymbolHash`。

### 12.3 CMT2

提交包含：

- 父提交；
- Root 对象 hash；
- 作者、时间、消息；
- qname → object hash 快照，覆盖该提交可见的全部对象。

对象字段指向其他对象时保存对方的 `ObjectHash`；依赖和语义链接保存对方 qname（`SymbolHash`），因此允许环和前置引用。qname 到具体版本的解析由提交中的快照完成，快照是提交的一部分，不写入目标对象；同一 qname 的历史版本由不同提交的快照区分。

评论列表通过 Root 引用，但修改评论不会修改技术、需求、概念对象。

### 12.4 Symbols

符号文件保存 qname 路径、名称、字段名等文本，用于显示和调试。对象落盘不依赖符号查找。

### 12.5 Pack

PAK2 包含对象、符号和提交记录。读取时优先 loose file，找不到时回退 pack。

版本 1 是旧格式，也是 push bundle 使用的传输格式：

```text
magic "PAK2"
version = 1
count: u32
records...
```

版本 2 是本地 pack 文件格式，在记录区后增加排序索引和 footer：

```text
magic "PAK2"
version = 2
count: u32
records...
index entries: kind (1) + hash (32) + record offset (8)
footer: "PIX2" + version + index offset (u64) + entry count (u32)
```

- 索引按 `(hash, kind)` 升序排列；
- 读取方从文件尾部读 footer，定位索引区，用二分法查 hash；
- 不需要读取整个 pack，也不需要把记录 payload 放入内存；
- 旧版本 1 pack 仍可读取，读取时顺序扫描记录头建立临时 offset 表；
- pack 不会被原地改写：新记录发布成自己的 pack，文件名是这个记录集的哈希（12.8）。已有 pack 原样
  保留即可，读侧按名字在多个 pack 上查找（`pack::find`/`pack::contains`/`pack::hashes`），记录集
  分布在多个 pack 上是读侧本来就支持的状态；文件名因此永远描述它实际持有的记录集；
- 索引是记录段旁边的一份声明，而不是记录段本身：本构建写出的 pack 里索引恰好列出记录段的每一条记录，
  整包落地前由 `pack::check_records` 逐条校验并要求两者一致（§12.8）；v1 与 v2 之间的转换写的是记录段
  （`pack::write_in_format`），因此「被校验的记录」就是「被发布的记录」；
- 旧版 Arche 不能读取版本 2 pack，会报 unsupported pack version；新版可以读取版本 1 和版本 2。

### 12.6 原子写入

所有 canonical 文件先写入 `.arche/tmp/`，校验后 rename 到最终路径。跨文件系统不允许 rename；`.` 内 tmp 与最终目录必须同一文件系统。

### 12.7 refs

- 分支 ref 指向 CMT2；
- ref 更新使用 CAS，比较 expected-old；
- 非 force 要求 fast-forward；
- push 在 ref 锁内更新；
- refs.transaction journal 记录多 ref 事务；
- `flock` 保护 ref 临界区；
- GC/repack 使用同一 ref 锁。

### 12.8 GC / repack

- GC 从 refs、`index`、`worktree` 出发计算可达记录：ref 指向的提交及其历史、提交快照里的
  对象、对象引用到的子对象，以及这些记录写下的符号；
- 可达不等于「已经存在本仓库」：push 先发布记录、再由 ref 事务决定分支是否前移，所以被拒绝的
  push、被删除的分支、rebase 丢掉的提交都会留下没有 ref 指向的记录，正是 GC 要回收的部分；
- 删除不可达对象和提交，以及这些记录命名的符号；符号只随命名它的记录回收——`intern` 也是
  「取名字哈希」的入口，没有记录命名的名字可能是别的操作刚写入、即将被命名的；
- pack 里的记录按同一可达集回收：含不可达记录的 pack 重写为剩余记录集，旧 pack 随之删除；
 重写的 pack 保持被替换 pack 的格式（全部是 v1 时仍写 v1），否则 `repack --legacy` 的产物会
 在下一次回收后变回 v2，服务端读不了 v2 时整个仓库不可用，而命令仍报成功；
- 评论不在对象图中，不参与 GC；
- 历史遍历的深度上限（`MAX_ANCESTRY_DEPTH`）限的是「一次遍历的一条父链」，不是仓库里的
  提交总数：可达集按提交去重，工作列表因此收敛，跨分支的总量不会让遍历停不下来，也不该
  让一个只是活得久的仓库永远回收不了（否则被拒绝的 push、被删除的分支、rebase 丢掉的提交
  再没有删除入口）；
- repack 有两种形态，写代价因此跟着「这次移动了什么」走，而不是跟着仓库规模走：
  - 传输结束后（push、clone、fetch、pull）走 `Repository::pack_arrivals`：把本次新增的 loose
    records 发布成一个**独立的 pack**，已有 pack 既不读也不重写。push 的收尾因此只写它带进来的
    那部分记录，而不是整个仓库的 pack；这个 pack 写在**仓库已有的格式**里（已有 pack 全是 v1 时
    写 v1），所以用 `arche repack --legacy` 为读不了 v2 的服务端准备好的仓库不会被下一次 push /
    fetch 换成 v2——那次传输本身仍然成功，转换掉之后只有对端读不了；
  - 显式 `arche repack` / `arche repack --legacy`（以及 pack 数超过 `MAX_PACKS` 时的合并）走合并：
    把 loose records 和所有已有 pack 合并成一个 pack，去重后删除旧 pack 和 loose records。已经只有
    一个 pack、没有 loose records、且格式就是本次要求的格式时不重写（`repack --legacy` 遇到 v2 pack
    会重写成 v1，`repack` 遇到 v1 pack 会重写成 v2）；pack 数超过上限的合并沿用已有格式，
    格式只由这两条显式命令改变；
  - push 也可以直接带来一个 pack（bundle 里的 pack record，或
    `PUT /<repo>/files/packs/<hash>.pack?push=<id>`）：它落地时同样按这个仓库的格式写
    （`pack::write_in_format` 只搬记录段、补上或去掉尾部索引，不把整包读进内存），v1 与 v2 之间
    的转换发生在发布这一步，被写的是这次带来的那个 pack，仓库的格式不变；因此发送方准备的格式
    不会变成这个仓库的格式，仓库里也不会多出一个自己读不了的 pack，而 push 照常成功；
  - 同机（本地路径）transport 的判据相同，它是同一个能力的第三个入口：记录树逐棵复制，但每一条记录
    都按「这个名字是不是这条记录」处理（`Repository::adopt_record`，与到达的 pack 走同一套判断）——
    名字与内容不符的记录哪里都不落盘；接收仓库已经能服务的同一条记录不重写，不能服务的那份
    （被 kill 的写者留下的半条记录、被覆盖过的文件）用这次带来的已校验拷贝修好。于是网络 transport
    的「修好坏记录 / 拒绝坏来源」在同机路径上同样成立，而不是「目标有同名文件就跳过」：跳过会把同一份
    数据在一端留成坏的、在另一端修好，而传输照常报成功。pack 不按字节复制
    （`Repository::publish_packs_of`）——它进入接收仓库的 staging area，走与「到达的 pack」相同的发布
    路径（校验形状、按记录集哈希命名、写成本仓库的格式）。把一个用 `arche repack --legacy` 准备好的
    仓库当本地远端来 push / fetch / clone，因此不会把 v2 pack 复制进去（那会让它为只读得懂 v1 的服务端
    整体不可用，而传输照常报成功），源仓库的格式也不会被这次传输改变；接收仓库已有的 pack 不读、不重写，
    复制代价仍然是两端之差；这次发布借的 staging area 是租约会话（与 fetch 同形），发布结束后
    区域与租约一起放弃，不在接收仓库的 `incoming/` 留下空闲租约（同机传输不会跑 sweep，留下的
    租约只能等人工或下一次 `arche gc`）；「接收仓库是否已有这个 pack」也按名字校验而不是看文件名
    存在——目标 `packs/<hash>.pack` 里未必是名字所说的那份记录集（追加而未改名的 pack），不一致就
    照常携带，否则这次传输会跳过它带来的记录集却报成功；
  - 发布 pack（`Repository::publish_pack`，传输收尾与 gc 重写都走它）同样不假设「这个名下就是这组
    记录」：名下站着另一个记录集的文件时，先把那个文件让到它自己挣到的名字上
    （`Repository::free_pack_name` → `name_pack`），再让这次的记录集落到挣到的名字上；只有被这次
    pass 读过并重写的 pack、以及内容正是这组记录的文件才被覆盖，让不出名字时宁可让这次发布失败。
    否则一次传输的收尾就会用 rename 覆盖掉另一组记录集的唯一副本；
  - 落地时站在「到达的 pack 挣到的名字」上的那个文件，按它自己的内容处理（`Repository::name_pack`）：
    只有内容也挣这个名的文件才是同一记录集的副本、可以删掉；内容属于另一组记录集的文件是同样被
    改了名的 pack，先把名字让给它自己挣到的那个名（必要时顺着这条链一个个让位）。名字只在没有
    文件占着时才会被占用，一个让不出名字的 pack 宁可让这次传输失败，也不覆盖它——它可能是那组
    记录集唯一的副本。改名/删除发生在整区校验通过之后，因此一次「什么都没发布」的失败传输不会
    改动接收仓库的任何记录集；整区让位与落位对「这个名字还能不能落」只有一个判据：名下要么空着、
    要么站着的文件自己挣这个名字（即它正是要写的那组记录集），因此一条让位链里被前一个条目解决掉的
    名字不会被当成「仍被别的记录集占着」，同一个名字也只规划一次；
- 「packs/ 下某个名字下的文件是不是这组记录集」只有一处实现：`pack::occupant(path, name)` 回答
  `Free` / `Earns` / `AnotherSet` / `Unreadable` 四种情形。传输的「接收仓库已经持有这个记录集」
  （`Repository::serves_listed`，客户端 fetch 的跳过问的就是它）、发布的让位（`free_pack_name`）、
  改名（`name_pack`）都问它，于是「同名文件怎么处置」（直接占用 / 覆盖 / 让位 / 拒绝）是同一条规则的
  四种结果，而不是四个入口各写一份；
- 读写记录集都不以「整份记录」为代价：`Repository::stored_packs` 与 `pack::records_of` 只持有
  「`(kind, hash)` → 这条记录的字节在哪里」（`pack::RecordPlace`），重写时按那个位置逐条抄进新 pack
  （`pack::PackWriter`，与 `pack::write_in_format` 同一条思路），可达集与垃圾集只用 `(kind, hash)`
  计算、从不碰 payload。一次合并或回收占用的内存因此是「记录集的索引 + 一条记录」，与仓库规模无关；
- 「pack 里的记录都是它名字所说的那份记录」这条不变量由**写 pack 的那一步**负责，而不是由读端在
  每次回答「有」时重新校验，两条写入路径合起来才覆盖所有 pack：
  - 从 loose 文件抄一条记录（`PackWriter::copy`）时按名字校验内容
  （`store::check_record_content`，校验的正是写进 pack 的那些字节），不一致就整次 pass 失败并把这个
  文件原样留在 loose 里——它读不出来（`store::serves_the_record` 答「不提供」），所以下一次传输会
  带上已校验的拷贝把它修好，这与 `adopt_record` / `publish_incoming` 的判据是同一个；
  - 整包到达（push 带来的 pack、`publish_packs_of` 复制过来的 pack、来自异常服务端的一次 fetch）
  在落地前由 `pack::check_records` 校验：被校验的是**记录段本身**，不是索引列出的那部分——逐条从记录区第一条
  走到最后一条，每条 payload 按它自己记录头里的名字校验，索引必须恰好列出记录区里的那些记录，header 的
  count 必须就是记录条数；`pack::write_in_format` 的格式转换写的正是记录段（不是索引的清单），所以
  「校验过的集合」与「发布出去的集合」必须是同一个。pack 里套的 pack 也一样（repack 会把它里面的记录当成
  这个文件的记录继续搬），但只下钻一层（`MAX_NESTED_PACK_DEPTH`）：更深的嵌套直接拒绝，调用栈深度不能由
  对端写下的字节数决定。不一致就整包拒绝：不会有任何名字进入本仓库；
  - 否则 (`store::serves_the_record` / `store::holds_the_record` 的 pack 分支只凭索引回答，
  `pack::check_file` 只看容器形状）一条名字与内容不符的记录会被答成「本仓库提供」：fetch 跳过对端那份
  正确副本、本地写的修复路径永远走不到，而 `gc` 以 ref 为根不会收它，坏字节就这样留在 pack 里；
  对 ref 更新来说更严重——`served_commits` 的停点正是按索引收进来的，而停点被跳过、不再读，
  于是一个「索引说 A、payload 是 B」的记录能把 B 的 parent 那条链拉进本仓库的过去，ref 就可以
  移到一个谁都没校验过的历史上（§14.3）；
- 一个仓库最多保留 `MAX_PACKS`（32）个 pack：每次合并都要重写整份记录集，所以每 32 次传输才做一次，
  一次 push 平摊下来的写代价约是它自己的差量，查找也只多几次索引二分；
- push、clone、fetch 成功后自动把新到的 records 发布成 pack（`pack_arrivals`）；失败只记录日志，
  不影响已经完成的传输；
- 未引用但已校验的上传记录由 GC 回收。

## 13. 工作区、暂存和源码

### 13.1 工作区

- `.arche/config` 保存 `remote=` 与源码 `source=` URL（以及对象格式）；
- `.arche/index` 保存暂存对象；
- `.arche/worktree` 保存工作区对象图；
- `.arche/HEAD` 指向当前分支/提交；
- `.arche/refs/heads/<branch>` 与 `.arche/refs/remotes/origin/<branch>` 保存分支与远端跟踪分支；
- 源码 commit 不落在单独文件里：它是 `Root.source_commit`，由 `arche source checkout` /
  `arche source sync` 写入；源码仓库的 Git 缓存是 `.arche/source.git`（`source/` 是迁移前的
  旧名，`Repository::open` 每次都会把它迁走）。

对象内容不可变，修改一个对象会产生新的 `ObjectHash`。工作区写入时会把对象图中的 `ObjectHash` 引用归一化到 qname 映射的当前版本，因此列表项和父对象始终指向最新内容；旧版本仍留在对象库中，由提交快照和 GC 管理。

### 13.2 暂存

与 v1 对齐：

- 对象级暂存，不做字段级暂存；
- `add` 对象时补齐父容器和必要引用；
- `status` 显示未暂存和已暂存 qname；
- `diff` 显示对象级和字段级差异；
- `reset` 只恢复 index；
- `reset --hard` 恢复 index 和 worktree；
- `commit` 只使用 index；
- 空提交需要 `--allow-empty`；
- checkout 有未提交修改时拒绝，`--force` 丢弃。

### 13.3 源码 worktree

- 根目录 `.git` 是普通非裸 Git 仓库的元数据目录；
- 源码文件直接位于仓库根目录，与 `.arche/` 并存；
- `.arche/` 通过 `.git/info/exclude` 和 `.gitignore` 隐藏；
- hooks、submodule 自动执行禁用；
- `source fetch` 初始化或 fetch 普通非裸仓库；
- `source checkout` 更新源码 HEAD；
- `source sync` 对齐 File/Directory 对象与源码树；
- `source changes` 输出 A/M/D/R；
- `source ls/cat/status` 保留；`source log` 在 v2 未实现，读历史文件用
  `arche source checkout <commit>` + `arche source cat <path>`；
- 源码仓库包含 `.arche` 时拒绝根 worktree。

### 13.4 source 语法

```text
--source path
--source path:start-end
```

- Directory/File 只接受 path；
- Namespace/Class/Struct/Enum/Interface/Method/Function/Mixin 接受 path 或行范围；
- Part 必须 path:start-end；

## 14. 远程与传输

### 14.1 URL

| URL | 传输 |
|---|---|
| `/path` / `file:///path` | 本地目录 |
| `http://host:port/<repo>` | `arche_server::serve` HTTP |
| `https://host[:port]/<repo>` | 同上，TLS |
| `ssh://[user@]host[:port]/<path>` | SSH 上的 `arche_server::serve_stdio` |

### 14.2 服务端库与 CLI

服务端是 Rust 库 `arche_server`，Foundry 可直接链接；`arche` CLI 只提供同一实现的入口：

```bash
arche serve --root <repos-root>
arche serve --root <repos-root> --listen 0.0.0.0:7700
arche serve --root <repos-root> --token <token>
arche serve --root <repos-root> --protect main --admin-token <token>
arche serve --stdio --root <repo-dir>
arche serve --stdio --root <repo-dir> --protect main --admin   # 由 forced command 决定
```

库接口：

```rust
arche_server::serve(&arche_server::ServerOptions::new(root).listen(addr).token(token))?;
arche_server::serve_stdio(
    &arche_server::ServerOptions::new(repo_root).protected(vec!["main".to_owned()]),
    arche_server::StdioIdentity::Client,
)?;
```

两条传输用同一个 `ServerOptions` 表达策略（root 与「只有 admin 能移动的分支」），并各自提供
「谁在推」：HTTP 是每个请求的 bearer token，stdio 是启动进程时给定的 `StdioIdentity`
（`Client` / `Admin`），见 §14.3。stdio 会话没有请求头可以携带 token，所以
`--token` / `--admin-token` 与 `--stdio` 一起用会被拒绝（`--admin` 反过来只属于 stdio）——一个
配置了却不会生效的策略不允许看起来生效。

受保护分支集合也按同一条原则对待：`--protect`（或 `ServerOptions::protected`）给的值**就是**
整个集合，重复给出是「这几个分支」，不是「默认的 `main` 加上这几个」——`--protect release`
保护 `release` 而不再保护 `main`，help 里写明这一点。集合本身在服务端启动时说出来，不留给
运维去猜：HTTP 的启动行是 `arche listening on <addr> (protected branches: <集合>)`，stdio 每条
会话在 stderr 上写 `arche-server: stdio session as <client|admin> (protected branches: <集合>)`
（stdout 是协议，所以身份和被保护集合都走 stderr），把这两个「配置了才生效」的值变成可读的
事实。取值也校验：`--protect` 的每一项必须是合法分支名（`validate_branch_name`），空串、带空白
的值在启动时报错——一个永远匹配不上分支的名字会静默地什么都不保护。空集合只在库接口上出现
（`protected(vec![])`），启动行把它写成 `none`，而不是看起来像忘了配置。

接受连接这一层也要有界，因为它是最容易被无成本打满的一层：一个常驻、默认无 token、
服务 root 下所有仓库的进程（Foundry 还把 `arche_server` 嵌进控制面进程），对端只建立
TCP 不发字节就能长期占住一个线程和一块缓冲区。所以 `ServerOptions` 提供
`max_connections`（默认 `MAX_CONNECTIONS` = 128，超出直接回 `503` 并关闭）和
`io_timeout`（默认 `CONNECTION_TIMEOUT` = 60s，按每次读写而不是按每个请求计，慢但一直在动的
传输不会被打断，停住的对端交还线程）；`accept` 失败只记日志、退避后继续，不结束监听循环——
一次连接在成为请求前被重置，或者进程的 fd 上限被占满，都不是「停止服务所有仓库」的理由。
`max_connections` 也没有 0 这一档：0 的下场是照常启动、照常 `accept`、然后把每个连接都回
`503 too many connections`，看起来像「服务端忙」而不是「配置让我谁都不服务」，而「0 表示不限制」
是它同样可能被读成的意思——两种读法这个服务器都没有，所以和两个 0 超时一样在 `validate()` 里
被拒绝，而不是被当成一种策略执行。
fd 是同一层的稀缺资源，所以按它来定界：一个 pack 索引持有一个打开的文件（`PackIndex::file`），
而服务一个 root 下所有仓库的进程会读到很多仓库的很多 pack。缓存的上限因此是**打开的文件数**
（`pack::MAX_OPEN_PACK_FILES` = 256，按一套满 pack 的仓库算正好是几个仓库的量），不是「缓存了
多少个目录」：超出时先丢目录已经消失的集合，再丢最久没被读到的那个集合，集合一丢它持有的索引
就跟着丢、文件随之关闭（`pack::PACK_CACHE` 对索引只存 `Weak`，自己不留句柄；条目在下次插入时
被清掉）。`EMFILE` 的下场不是某个仓库变慢，而是 `pack_index` 失败、每个仓库的每次查找都回错，
所以「按托管规模计费」这一项在 fd 上必须先消掉。

token 在读完头之后、读 body 之前判定：未认证的对端不能先让进程持有它声明大小的 body
（body 的大小有兜底，但时间与内存仍然是它要的）。

「一次请求最多占多久」是一个按**请求**计的期限（`Deadline`，默认
`REQUEST_TIMEOUT` = 600s，从请求的第一个字节算起），它不是按操作计的：对端在每个窗口里发一个
字节就永远不触发 `io_timeout`。这个期限同时管**应答**，而且理由对称——`MAX_CONNECTIONS` 限的是
同时被服务的连接数，不是连接的时长，而对端在每个窗口里读走几十个字节也永远不触发写超时，于是
一条 128 MiB 记录的应答可以只因对端的读取速度而拖上任意久，128 个这样的对端就把连接槽永久占满
（默认无 token，`permitted` 对 `token: None` 放行）。所以写和读用同一个期限：`write_response`
每写一块都用「这次请求还剩多少」作为写超时，超时就断开，日志里那一行写明是「应答没有被读走」，
而不是一个看起来像泄漏的槽位；请求自己的时间用完之后写答复的那一次例外地拿到一个
`io_timeout` 窗口，因为「你的请求超时了」这条 `400` 是客户端唯一能知道自己为什么被断开的途径。
`refuse_connection` 那条 `503` 同样按一个期限写，读不走的拒绝不能比一个请求活得更久。

这两个数都没有「0 表示不限制」这一档：0 等待在 socket 上是被拒绝的参数（`set_read_timeout` /
`set_write_timeout` 回 `InvalidInput`），而 0 时限的请求在读第一个字节之前就已经超时，于是服务端会
照常启动、照常 `accept`、然后让每个请求都失败，错误文本还指向请求而不是配置。所以
`validate()` 在启动时拒绝它们（和 `--protect` 的非法分支名同一条规则：不能生效的值不允许看起来
生效）。被信号打断的读写（`ErrorKind::Interrupted`，EINTR）不当作对端出错：`write_all` /
`read_to_end` 的语义就是重试，这里的每块读写也重试——Foundry 把 server 嵌在会为自己子进程收信号的
进程里，不重试就会把一次本来会成功的传输截断在一半，客户端收到的字节少于 `Content-Length` 里承诺
的，日志里只有一行 `Interrupted system call`。

body 的上限按**请求种类**分级（`arche_server::Body`）：整包 push 一个 bundle 是
`MAX_BUNDLE_BODY`（128 MiB），一条记录是 `MAX_RECORD_BODY`（32 MiB），一份评论表是
`MAX_COMMENTS_BODY`（64 MiB）；stdio 的 `BUNDLE` / `COMMENTS` / `PUT` 用同一组上限（`PUT` 由
`Body::of_a_record_write` 按相对路径判，两条传输问同一处）。一个数管所有种类会让「一条记录」
花掉整包 push 的预算。**一个 pack 不是一个档的记录**：`PUT /<repo>/files/packs/<hash>.pack` 承载的是
一份记录集，与 bundle 里的 pack record 是同一份字节，所以它的档位与 bundle 同源（`Body::Pack` →
`MAX_BUNDLE_BODY`）——否则 12.8 写下的「逐条记录上传一个 pack」在 pack 大过 32 MiB 的仓库上永远
不可用，而同一个 pack 走 bundle 能收、走逐条上传被 400，取的方向（`MAX_RESPONSE_BODY` 128 MiB）也
与它不一致。这几个上限管的是**一个请求**，进程实际持有的
量由 `MAX_IN_FLIGHT_BODIES`（2 × `MAX_BUNDLE_BODY`）单独限住，而不是
`max_connections × 每个请求的上限`——那是 128 × 128 MiB ≈ 16 GiB，而 Rust 里分配失败是
abort，Foundry 嵌进的是承载一切的进程。声明长度先计入这份进程级预算才被读取，超出的请求回
`503`；请求回答完额度退回。body 也不再被复制：请求头与 body 本来就在同一块缓冲区里，body 就是
那块缓冲区的尾部（`handle` 只把头部原地丢掉），整包 push 不会在 `buffer` 之外再持有一份同样大小
的副本。

答复这一侧有同一组界，因为答复的大小是**仓库**的而不是请求的：`GET /<repo>/files/<relative>`
里的名字可以是一个 pack，而 pack 是一份记录集（listing 就是按这个名字提供它的），
`GET /<repo>/refs` 每条分支一行，`GET /repos` 每个仓库一行。所以：

- 一条记录的答复按 piece 读（`Repository::read_record` → `pack::find_into` →
  `PackIndex::read_payload_into`，64 KiB 一块），每块先计入进程的答复预算再进入答复本身；记录
  大于 `MAX_ANSWER_BODY`（128 MiB，正是客户端 `MAX_RESPONSE_BODY` 拒绝超过的那个数：比它大的
  pack 任何 `arche` 客户端都取不下来）回 `413`，进程此刻没额度回 `503`（可原样重发），两种情况
  下读取都在那一块停下，而不是把仓库大小变成一次没记账的分配；
- ref 清单与 `GET /repos` 在**边算边计数**：每行先计入预算与上限再拼进答复，超了回同一句 `413`
  / `503`，而不是先拼完再看；
- 进程实际持有的答复由 `MAX_IN_FLIGHT_ANSWERS`（2 × `MAX_ANSWER_BODY`）单独限住，与请求体
  的预算同一条规则、同一份实现（`body::HeldBytes`）；额度随答复本身走（`body::AnswerBody`
  带着它），所以它从读到写一直算在这个请求头上，答复写完才退回——而不是路由返回就退回，那时
  字节还在写；
- 清单仍然是唯一「按页回答」的答复（`LISTING_PAGE_BYTES`，整份超限回 `413`），因为它是唯一
  按页就能读完的东西：记录与 ref 清单没有分页形式。评论表（`GET`/`PUT /<repo>/comments`）是
  整表构建的，所以先受上限与预算判断、再计入预算——它的峰值是 store 自己那张表，不是文件。
  这条规则写在 `answers::comments_answer`，两条传输问同一处：stdio 的 `COMMENTS` 与
  `COMMENTS <len>` 同样在限额内回 `ERR`，而不是因为会话本来就把整表拿在手里就整表写出——
  否则同一张表在 HTTP 上被 `413`、在 stdio 上照发。
- 一条记录**读不出来**（loose 文件的 I/O 失败、pack 的索引读不出来）回 `500`：名字在进入读取
  之前已经过 `valid_record_path`，所以剩下的都是这台服务器读不出它，与请求无关。`400` 只留给
  「这个名字不是一条记录的路径」（`RecordAnswer::InvalidName` 与 `answers::INVALID_RECORD_NAME`
  那一句，stdio 上是同一个句子的 `ERR`）——否则一个读不出来的 pack 会让这个仓库每一份记录都被
  说成「你的请求错了」，而两种失败在客户端那里应当能分开。
- 暂存区**写不进去**（`PushSession::stage` 的 `metadata`、`Repository::stage_incoming` 经
  `.arche/tmp` 写进区域：盘满、区域或 `tmp` 不可写、只读挂载）同样回 `500`，理由与上一条相同：
  这条记录的名字与载荷都已经过检查，剩下的是这台服务器写不出暂存区，与请求无关；stdio 上 `PUT`
  的同一个失败本来就是一行 `ERR`。`400` 只留给请求自己的问题：「名字不是一条记录的路径」、
  「会话名不是本 server 给出的」、「bundle 里的记录不是一条记录」（零哈希、对象载荷太短），这些
  与暂存区的 I/O 失败由错误类型区分（`staging_answer` 按 `SessionFull` / `SessionGivenUp` /
  `NoSuchSession` / `InvalidSessionName` / `InvalidBundleRecord` 的类型分派，其余一律当服务端
  失败），不靠错误文本。
- stdio 这一侧的契约是**一条命令一个应答**：凡是请求体已经按声明长度读入、流仍在步上的失败
  （评论表读不出来、合并失败、`PUSH` 开不出会话），都回一行 `ERR` 说出原因并让会话继续服务，
  也就是 HTTP 用 `500` 说的同一件事；只有「声明长度本身把后面的流框住了」的那种失败才结束会话。
- 清单类命令（`REFS`、`LIST`、`LIST <branch>`、`PAGELIST`）失败时只写那一行 `ERR`，**不写**
  `END`/`MORE` 帧尾：帧尾是「这是一份清单」的意思，而失败不是清单。所以读清单的一侧必须把
  `ERR` 当成整条应答来读（`arche_client` 的 `listing_refusal`：`ERR` 或 `ERR ` 开头的行在
  记录名与 ref 行里都不可能合法），而不是当成一个名字继续等帧尾——否则对端在等下一个命令、
  这一端在等一个永远不会来的 `END`，两端互相阻塞且没有超时能解开。

HTTP API 保留：

```text
GET  /repos
POST /repos
GET  /<repo>/refs
PUT  /<repo>/refs
GET  /<repo>/files
GET  /<repo>/files/<relative>
PUT  /<repo>/files/<relative>
POST /<repo>/push-session
POST /<repo>/push
```

逐条上传的 push（`PUT /<repo>/files/<relative>?push=<id>`）先把记录放进一个 staging 区，
再由 `PUT /<repo>/refs?push=<id>` 发布。这个 id 是**服务端命名**的：`POST /<repo>/push-session`
开一个会话，它的区域按 `incoming/` 的名字与租约规则由服务端取（`PushSession`，前缀 `push-`），
应答体就是这个名字，此后同一上传的每个请求都带着它。客户端自选名字不行——没有任何东西能区分
「两个客户端选了同一个名字」和「一个客户端发了两次」，两者会落进同一个会话：一个区域装着两个
上传的记录，先到的 `PUT refs` 会把另一个还在写的记录一起发布，而它剩下那些记录随后落到一个已被
那次发布放弃的区域里，`arche push` 于是以「commit 不在本仓库」失败，原因在错误里看不出来。所以
`PUT files?push=<服务端没开过的名字>` 与 `PUT refs?push=<同一个名字>` 都回 `400`（`no push
session`），而不是按请求带来的名字新开一个会话。会话名与区域名是同一个名字，两者都只由服务端给出，
客户端只把它原样带回来。

会话是这次上传的**容量单元**，所以它有两个界，而不是只有「多少个会话」和「多久没人访问」：
`PUSH_SESSION_BYTES`（= `MAX_BUNDLE_BODY`，128 MiB）限住一次上传最多落多少字节，`MAX_PUSH_SESSIONS`
（256）限住进程同时为多少个上传暂存。只限数量与空闲时长是不够的——客户端每发一条记录都在**访问**自己
的会话，`PUSH_SESSION_IDLE` 对「一直在传」的客户端永远不会到期，而每条记录自己的上限（`MAX_RECORD_BODY`
/ `Body::Pack`）只管一个请求：没有第二个界，一个会话可以一直写下去，把 Foundry 与其他仓库共用的那块盘
写满。一次上传最多占「一次 push 能带走的东西」，所以逐条上传与整包 push 的界是同一个数；超出的记录回
`413 Content Too Large`，该会话随即被放弃（已经写下的记录一起删掉）：这次上传不可能被发布，留着只是
占着盘等空闲回收。进程的总量因此是 `MAX_PUSH_SESSIONS × PUSH_SESSION_BYTES`（32 GiB），是一个数，
而不是「由客户端发多少决定」。开一个会话时表满（`MAX_PUSH_SESSIONS`）回 `503 Service
Unavailable`：那是这个进程此刻的状态，会在某个上传被发布或空闲回收后自己结束，所以答案是「稍后
再试」，不是「你的请求写错了」（`400`），也不是「服务端坏了」（`500`）；同一条路径上真正属于服务端
的失败（staging 区或它的租约写不出来，`PushSession::open` 的 I/O 错误）才是 `500`。这两类由错误类型
区分，不靠错误文本。表登记的是**跨请求**还占着区域的会话，所以整包 push（`POST /push`）不在其中：
它用 `PushSession::open` 开一个自己的会话，在这次请求内暂存、发布并放弃，从不进表，因此表满不会拒绝
它，它自己能失败的也只有区域/租约这一种，也就是 `500`——同一个 `TooManySessions` 不会从 `POST /push`
这条路出来，两条路径不共享这个状态。

「这条记录属于这次上传」与「这条记录写进盘」是**同一步**（`PushSessions::stage` → `PushSession::stage`）：
会话在注册表里被取到后一直被钉住，写盘期间会话不会被回收，写完之后才可能被 `PUT refs` 发布或被放弃；
反过来，`PUT refs` 先到（或会话到期、超界）之后的记录会被拒（`409 Conflict` / `400`），而不是写进一个
已经不属于这次上传的区域。旧写法先查会话、再拿起区域名当普通字符串写盘，中间那段窗口里 `PUT refs` 可以
把区域搬走并删掉，随后的 `write_atomic` 会自己把目录建回来：磁盘上留下一个**没有租约**的区域，注册表里
没有这个名字，`publish_incoming` 再也不会看到它，只能等下一次 sweep 按「无主」收掉——而这次 `PUT files`
已经回了 `200`。

`/<repo>` 这一段是仓库名，`POST /repos?name=` 写下的名字与请求路径里的名字按同一条规则判
（`validate_repository_name`）：路径段先按 `decode_query_value` 解码再判，所以带空格、`?`、`#` 或
非 ASCII 字符的名字在 query 里照写、在路径里写成 `%20` / `%3F` / `%23` / UTF-8 百分号编码，两侧
指向同一个仓库——不这样，`/a%20b/refs` 会被读成仓库 `a`，静默地读写另一个仓库。解码后仍不是一个
路径段（`/`、`..`、控制字符）或百分号编码本身不合法时回 `400`：那是请求的错，客户端才不会把
「这个名字不行」读成「服务端坏了」。名字本身合法、但这个名下**没有仓库**（目录不在，或 `.arche`
是终止的 `arche init` / `arche clone` 留下的未完成初始化）时回 `404 Not Found`，正文写明是哪一
种：那同样是请求的答案（remote 拼错、Foundry 的 project 名与目录名不一致），客户端据此去看自己的
名字；只有 `.arche` 在、却读不出来（引用事务 journal 重放失败、表写不进去）才是服务端的失败
`500`。两者由 `Repository::open` 的错误类型区分（`NoSuchRepository`），不靠错误文本。
**名字已经被占用**时回 `409 Conflict`，而不是 `500`：已经是一个
仓库、另一个初始化正在填这个目录、或 `.arche` 根本不是目录，都是 `AlreadyExists`
（`Repository::init_with_source` 的应答），是请求层的答案——幂等创建（一次丢了应答的重试、准备阶段再
跑一次、两个客户端同时建同一个名字）据此能读出「名字被占，那个仓库已经在那儿」，而不是一个只能当终局
错误的 `500`；建不出目录、骨架或 bootstrap 提交写不进去这类才是服务端的失败，仍然是 `500`。两者由
错误类型区分，不靠错误文本（与 `staging_answer` / `push_answer` / `session_answer` 同一条规则）。
`GET /repos` 反过来只列出能读的目录：名字不是一个路径段的
不列，名字不能无损转成 UTF-8 的不列（路径段解码到 UTF-8，这种名字没有任何请求能拼出来），被终止
的 `arche init` / `arche clone` 留下的未完成初始化（`.arche` 里还有 `init.lock`，
`Repository::open` 会拒绝）也不列——列举出来的名字必须都能用，否则列表里的仓库每个请求都失败。

全量记录清单按页返回：`GET /<repo>/files?after=<cursor>`（`after=` 为空是第一页），
结束页以 `END` 结尾，还有下一页时以 `MORE <cursor>` 结尾；不带 `after=` 的请求仍返回
整份清单（旧客户端）。stdio 的对应命令是 `PAGELIST\t<branch|空>\t<cursor>`，旧客户端的
`LIST` / `LIST <branch>` 也还认。清单每个记录一行，条数随仓库规模增长，所以一次应答的大小不能由
仓库规模决定：客户端每读完一页就取这一页的记录，再要下一页。

这四条读清单的入口（HTTP `GET /files`、stdio `PAGELIST`、`LIST`、`LIST <branch>`）走同一个实现
（`arche_server::listing_answer`），规则只有一份：同一个上限 `LISTING_PAGE_BYTES`，同一次分支名校验，
同一个「分支不存在」的答案。整份清单的形态（HTTP 不带游标、stdio `LIST`）只为不认识分页的客户端
留着，并且只在这份清单整份放得进同一个上限时才回答：放不进就回 `413 Content Too Large`
（stdio 是 `ERR ...`）并让对端按页取，而不是把一份大小由仓库决定的应答拼出来再发出去。

清单命令的失败也是一条应答，而不是一份清单：stdio 上它是一行 `ERR ...`、没有帧尾，会话继续
服务下一个命令，所以读清单的一侧先判断这一行是不是拒绝（见 §14.2 的 stdio 契约），HTTP 上它
是 `413`/`404`/`500` 加正文。两端「读清单」的循环因此都不会为了等一个帧尾而永久阻塞。

分页的边界由对端命名，所以两端的循环都要有界：下一页的游标必须严格前进到上一页
游标之后（清单有序，否则就是在重复同一页），并且一次清单最多读 `MAX_LISTING_PAGES`
页、一次传输最多重新列 `MAX_RELISTS` 次；超出的传输失败，而不是永不返回。分支在
清单过程中被别的客户端删掉时，记录清单自己读一次分支并回答「分支不存在」
（HTTP `404` + `branch not found`，stdio `ERR branch not found`），与 ref 清单
把这种分支当作不存在一致，两者都不是一次失败的 pull。

清单按「仓库内容版本」缓存：记录集自身的版本（`.arche/records.version`，见下）加，
分支清单再加上该分支的 tip。第一页算一次整份清单，后续页是同一份结果的切片，所以一次传输的
代价是 O(记录数) + O(页数)，而不是页数乘以记录数——否则页数随仓库规模增长，同一次 clone 会让
服务端把整条历史与所有 pack 索引重算页数次，这正是分页要避免的。切片也不是从清单开头数到游标：
游标指向的是一个已排序序列里的位置（`RecordListing::iter_after` 对两份有序 `Vec` 各做一次二分），
所以第 k 页的代价只是它自己携带的名字，与页号无关；逐条跳过会让「页数 × 记录数」从切片这一侧
重新出现，而且每一页都要付一次，包括缓存命中的那些页。仓库变了（记录集的版本或 tip
变了）才重算；版本在计算前后不一致时这次结果不缓存，下次请求按新版本重算。正在改动记录集的
操作期间的清单同样不入缓存（版本里的操作数不为 0）：那份清单描述的是一个搬了一半的记录集，
而传输靠「重新取一份清单」修掉刚被删掉的名字，重取的必须是当前树上的内容（见下面记录集版本一节）。

缓存的界是「名字占多少字节」，不是「缓存了多少个仓库或分支」：清单大小是仓库的记录数，
一次请求就能让它存在，所以「每个仓库一个条目」什么也没限住——一个分支可以是上百万条名字，
16 个这样的条目就是 GB 级内存，为的是没有请求在读的仓库。界因此是**整个进程**的
`CACHE_BYTES`（64 MiB 量级，约等于一个客户端能整份收下的清单），所有仓库的条目共用，
满了按最旧优先淘汰。符号部分是仓库级共享的：分支清单和全量清单都列出全部符号，所以它只走一次、
只存一份 `Arc`，N 个分支不再各存一份几乎相同的名字表。超过整份预算的清单不入缓存——按页重算，
而不是让对端决定的大小在进程里常驻一整个生命周期。

记录集的版本是一个定长文件（`.arche/records.version`：24 字节 = 标识 8 + 变更计数 8 +
正在改动它的操作数 8，`crate::records`）。计数写在文件里而不是靠文件长度：
版本只需要「与清单算出来时不同」，所以定长槽位就够了；按追加一个字节计数会让文件大小等于
这份记录集历史上搬动过的记录总数，远大于它当前的记录数，而且只增不减。这三个数在
`records.lock` 下「读 → 写」，两个写者因此拿到不同版本；文件整份原子发布，读到的要么是旧数字
要么是新数字。一次**操作**记一次变更，不是一条记录一次：`records::Operation` 就是这次操作本身，
`Repository::write_guard`（以及 `gc` 用的独占侧）打开它、`arche add`/`arche commit`/`publish_incoming`/
`repack`/`gc` 都在它里面写，三个 loose store 与搬运文件的每一步都经 `Operation::writing` 记账，
所以第一次写记一次变更、其后每一条记录只多拿一次内存锁、不再碰磁盘，而且是在**搬动第一条记录
之前**记——版本是读者用来比对的依据，所以它必须先于记录集变成新的那一个；版本写不出来就是这次
操作起点的错误，它在动第一条记录之前就停下，记录集不会在没有版本的情况下被改动。
一次操作没有写出任何记录就不动版本（例如内容寻址下重存一个已有的对象、一次没匹配到任何对象的
编辑），算出来的清单因此仍然有效；`RecordChanges` 那种「pass 自己记一次」的独立类型不再需要，
记账收口在 `write_guard` 这一处。

「这次有没有记录要写」按内容判，而不是按名字在不在：loose 记录直接写在最终名字下，被 kill 的
写者、被打断的拷贝、旧版本写下的文件都会在名字下留下不是这条记录的字节——而这样的记录读不出来，
引用它的历史在服务端被拒（`verify_record` 按名字与内容校验），`gc` 也不会收（活记录的名字指着
它）。所以三个 loose store 的写入口（`store::LooseObjectStore::write_record`、`CommitStore::write`、
`SymbolStore::intern`）跳过写的条件是「已经存着的字节就是这些字节」（`store::holds_the_record`：
loose 文件按内容比、pack 按已被整体校验过的记录集索引查），不是「这个名字下有东西」。否则一次本地
重写会把坏记录当成已有记录跳过，而唯一还能修它的入口只剩下「从另一个仓库传一份过来」。同一个判断
也是 `Repository::adopt_record`、`publish_incoming`、同机传输的逐条复制，以及一次 fetch 的「这条
我已经有了」（`Repository::serves_listed` → `store::serves_the_record`，`fetch.rs` 里那次跳过问的
就是它）用的，而这两个问题只有一个所有者：`store::serves_the_record` 回答「这个仓库能不能提供
kind/hash 这条记录」（loose 按内容、pack 按已被整体校验的记录集索引），`store::holds_the_record` 是
同一个判断在手里已有字节时的快路径（先比长度、再分块比内容，不把文件读成第二份），
`store::stored_record` 只回答「名字被占」。名字与内容不符的记录到哪都按「没有」处理，本地写、同机
传输与网络传输于是对同一条记录给出同一个答案——客户端不再各写一份 fallback，也不再自己从路径前缀
重推 `PackKind`（`listing::record_named` 是名字读回记录的那一处）。

只有一次变更还不够：变更计数在整段操作里只动一次，而记录是一条条搬的，所以中间那段时间里
版本命名的是一个记录集已经不在的状态。所以版本里还有第三个数：这份记录集此刻被几个操作改着。
操作在动第一条记录之前把「变更 +1、操作数 +1」一次写进文件，等它覆盖的最后一条记录落地
（`InFlight`）再把操作数 -1，读者于是只要读一次版本文件就知道「这份记录集静止不静止」
（`records::Version::settled`），不用碰任何锁。操作数不为 0 时算出的清单照常算、照常回答，但
**不入缓存**（`listing::store`），而且算完之后版本或静止状态变过的结果同样不入缓存。这就是
列表缓存的完整不变量：缓存里的条目永远对应一个**已经发布且不再移动**的记录集。

文件里的操作数会活过写它的进程：被 kill 的操作再也回不来把那 1 减掉。所以每个操作还在
`.arche/records.leases/` 下持有自己的一个租约文件（独占 OS 锁：文件先在 `tmp/` 下建好、锁上，
再 rename 成租约名，所以目录里出现的名字一定已经有主）。它不再是「有没有人在搬」的答案——
那个答案现在是版本里的操作数——而是「这个操作数还活着吗」的依据：读者只在操作数不为 0 时
探一次这些租约，而且用**共享侧**探（操作持有的是独占锁，共享侧取到即说明没有活着的操作持有它，
这 1 是 kill 留下的，于是清成 0 并照常给出「静止」的答案）。共享侧之间互不相斥，所以两个并发
读者探到同一个答案，谁也不会把对方当成「正在搬动」的操作；而每个操作的租约是它自己的文件，
读者探的那把锁永远不是写者要拿的那把，只读请求也就不会挡在任何操作的开始前面。取不到锁的其它
原因仍按「不确定」处理成「未静止」——重算一份清单，而不是留下一个错的。租约随进程释放，操作
结束时删掉自己的名字，读者修掉被 kill 的操作数时顺手删掉它留下的那些（被 kill 在「拿了租约、
还没记操作数」之间的，由下一个操作开始时清扫），所以被 kill 的操作既不留残余，也不会出现
「一次 kill 就让这个仓库的清单缓存永久关闭」。只被读的仓库会把这些名字留到下一次写；而更早
版本共用的一份租约文件（`.arche/records.pass`）已经没有任何读者，`Repository::open` 打开仓库时
顺手删掉它（尽力而为，只读检出删不掉也不影响可用性）。

`incoming/` 的暂存区租约与这里的记录集租约是同一个实现（`util::Lease`），所以租约的三条规则
只有一份：名字只在锁已经拿到之后才出现（文件在 `tmp/` 下建好、锁上，再 rename 成名字，发布名字
与发布锁是同一步，因此「名字在、没人持有」永远只意味着持有者已经不在）；「还有没有持有者」永远
用**共享侧**问（持有者持独占锁，任意多个问者互不相斥，也不会把彼此读成持有者）；回收无主名字
尽力而为（取不到锁、删不掉就留给下一次，不失败调用方的操作，也不区分 `incoming/` 与
`records.leases/`）。租约名字的「看 → 发布/删除」两步在同一把 `tmp/leases.lock` 下：收集者不会
删掉发布者在它的「看」之后刚挂上的名字，发布者也不会接管收集者正在删的名字。这把锁只覆盖
「看名字」和「发布/删除名字」这两步：名字删掉之后，它保护的暂存区在锁外删除，所以一次清扫删
一份大暂存区时不会挡住同一仓库的其它租约发布（每次记录集改动、每个 push 会话，包括调用方
自己持锁时取的租约）；中间被 kill 只会留下「有区域、无租约」，而「没有持有者的租约」本来就是
清扫的判据，下一次扫描照样把它收掉。`init.lock` 与 `clone.lock` 也走同一步发布
（`util::take_lock_file`），所以生命周期的那两个名字同样没有「文件先建、锁后加」的窗口——读它们
的人（`Initialisation::claim`、`clone_leftover`）读到的空闲只意味着持有者已经不在。

版本也不能从目录时间戳读出来：记录存放在三层 fanout 路径下（`objects/<aa>/<bb>/<hash>`），
在已有叶子目录里新增、删除或 rename 一条记录只改最里层目录的戳，`objects/` 自身的戳不变
（256 个 `<aa>` 铺满之后就再也不变）；`packs/` 同样不行——repack 发布新的 pack 并删除被它
替换的 pack，改的是文件而不是目录。目录戳读错方向的后果是持久的：被删掉的名字仍留在
缓存清单里，客户端取它得到 `404`，重取清单仍是同一份（版本没变），fetch 直接以
「gone, and a fresh listing still names it」失败，直到无关写入改了某个戳。所以每条写记录、
移动记录、删除记录的路径都在它所属的操作里记这次变更：三个 loose store 与 `publish_incoming`、
`repack`、`name_pack`、`gc` 经 `records::Operation::writing` 记账；把记录树复制进本地远端的
传输也不需要自己报告——它把每条记录按名字交给 `Repository::adopt_record`、把 pack 交给
`Repository::publish_packs_of`，两者都经同一个 `records::Operation::writing` 记账，于是它持有的
`write_guard` 覆盖的仍是同一次变更，与网络传输的到达一致。
读版本只要一次 24 字节的读，而「静止不静止」也来自同一次读：清单每次请求都读它，所以这个判断
不能比一次读更贵（也不能是一把锁）。

游标只是「对端清单里的一个位置」，所以若干页只在对端清单的依据没变时才算同一份清单。
分支清单的依据是这个分支的 tip
（`Repository::branch_record_listing` 走该分支的父链和这些提交快照里的 object）：分支在传输
过程中被 `arche push --force` 改写到另一个提交（不是后代）时，下一页就会按新历史生成，旧历史
里排在已读位置之后的名字一页都不会出现——既不会被请求，也不会回答「不存在」，而 `complete`
只统计真正收到的名字，于是它仍为 true，ref 被指到那个只带了一半记录的提交上。所以一次分支
清单走完所有页之后要复核一次 ref 清单（HTTP `GET /refs`，stdio `REFS`），tip 变了就按新 tip
重取这份清单（`listing_branch_moved`），上限同样是 `MAX_RELISTS`；用尽上限时传输不再失败，
而是不再指向任何 ref（`complete` 置假）并正常结束——分支正被并发 push 不是一个「读不出来的
应答」。

全量清单（`Repository::all_record_listing`）的依据不是 ref 而是记录树：它列的是仓库里存着的每条
记录，删分支、强推都不会让已经存下的记录从清单里消失，只有 gc 会删记录。所以分支在它的 walk
期间出现或被快进，不会让清单少掉任何名字：原有的名字仍然列出，覆盖它们的那一页仍然会读到
（游标是按名字分段、一直走到清单结束）。而 gc 收掉的记录只属于「已经没有任何 ref 指到的
分支」，正是这份清单不再列出、这次传输也不该指向的那些分支。因此全量清单不按 ref 复核、也不
重取，而是**逐分支**判断能否指向：只有 tip 与「读完这一遍清单时所依据的 ref 清单」相同的分支
才被指向（`publish_and_point_at` 的 `anchored` 参数），其余分支留在原处并记入
`FetchTransfer::stale`。这样一页读一遍就够，并发 push 既不会让整份清单重走，也不会让传输失败。

这条「什么 ref 可以指向」的规则只有一份实现（`point_at_listing`），三种传输都走它：
清单给的分支集合（不在里面的分支 = 远端删了，ref 随之 prune）、`anchored` 里的 tip、
传输是否带全了清单上的名字（`complete`）、以及该 tip 的 commit 记录能不能在本仓库读到
（`has_record`）。本地远端逐棵树复制记录，所以前两项恒成立，但第三项不是：`copy_tree`
是逐树、非原子的，中途被杀就会留下一条指向读不出来的提交的分支。以前本地传输自己写一遍
`set_ref` + prune，于是同一种远端状态在 HTTP/SSH 上被判成 stale、在本地被静默记成远端 tip，
随后 `pull`（按这条 ref rebase）、`checkout`（按这条 ref 建本地分支）才在 `read_commit`
上失败。现在本地传输也只产出「它读到的 ref 清单 + 它带来的记录」，由同一处规则决定哪些 ref
可以指向、哪些进 `stale`，由 `complete_refs` 重取并在仍不就绪时报错点名分支。

清单和它列出的记录属于两个时刻，而两边都会移动记录：repack 写到新名字并删掉旧 pack，
GC 删除没有 ref 和表指向的记录（loose 记录与 pack 内的记录同规则）。所以一份清单给出的
名字可能在被取时已经不在。名字取回 `404` / `ERR record not found` 时，传输继续取这一份
清单剩下的名字，走完再重取一次清单：新清单不再列出的名字就是被回收的那些（按定义没有
任何分支需要它们），不再取；仍在列出、而对端仍给不出的名字说明对端声称有却服务不了，
传输失败而不是当作过期跳过。只有 `404` / `record not found` 表示名字已不在，`500`、
`403`、`400` 属于请求本身失败。

一次 GC 收掉的是一批记录（被拒绝的 push 留下的提交、它们快照里的全部 object、只被这些
记录命名的 qname），而它们都在它之前的那份清单里，所以重取清单按轮次计而不是按名字计：
同一轮里消失的名字由同一次重取清单一起回答，`MAX_RELISTS` 限的是重取次数；按名字计会让
一次回收把一次合法传输变成失败，按名字各重取一次清单也会把代价放大到与消失的记录数成
正比。

跳过被回收的名字意味着这次传输可能只带到了某个提交的记录而没带到它快照里的 object
（提交记录排在 object 之前）。所以 `refs/remotes/origin/<branch>` 只在这次传输带齐了它读到
的每份清单给出的名字（`publish_and_point_at` 的 `complete`）、并且这个分支的 tip 就是这份清单
所依据的 ref 清单给它列的那个 tip 时才移动，否则 ref 留在原处：
一次不完整的传输无法用「提交记录读得出来」证明整条分支读得出来，而逐个 ref 去证明需要遍历
整条历史、逐个快照条目 stat，那是与仓库规模成正比的读取，不能放在 `gc` 与其它写者排队的
维护锁里。留在原处的 ref 由下一次传输补齐：下一次清单就是「远端还剩下什么」，带齐之后再移动；
远端不再列出的分支连同它的 remote-tracking ref 一起删掉。

留在原处的 ref 与「远端没有这个分支」是两件不同的事，而它们在磁盘上看起来一样：都是一条
remote-tracking ref 指着一个不是远端当前 tip 的提交（或根本没有这条 ref）。所以传输把「这次
没带回来的分支」报给调用方（`FetchTransfer::stale`），连同它最后读到的那份 ref 清单一起交出
（`FetchTransfer::refs`）：`pull --discard` 只在这个分支被补齐到清单给的 tip 之后才重置分支、
index 和 worktree，否则失败并说明是这次传输没带回来——把本地提交丢掉之后落在一个远端已经
不在的提交上，是它唯一不能做的事；`clone` 先把每个分支补齐再建仓库（上限 `MAX_RELISTS`），
仍然带不回来才报「传输没带回来」，而不是把「ref 没被指向」说成「远端没有分支」。这些错误
都让调用方重跑同一个 clone，所以一次失败的 clone 不在目标目录里留下 `.arche`
（`CloneCleanup`：失败时删掉它自己建的那个目录，只有成功才保留）——留下的仓库会让重跑撞上
`.arche already exists`，而它用 `Repository::open` 能正常打开，用户看不出它是失败的 clone
的残留。「它自己建的那个」由建目录的那一步回答，而不是 clone 开始前看一眼目录：`.arche` 与目标
目录各由一次原子的 `create_dir` 认领（`Repository::clone_claiming`），失败回收只删认领成功的
目录，所以同一目录里并发的另一个 clone、`arche init`、或准备阶段与人工各跑一次的同一条
命令都不会被这次回收删掉它正在写的仓库——`exists()` 之后到建目录之间是没有任何互斥的一段，
`arche clone <url>` 默认目标目录还是 `.`。认领同时拥有整个建立过程：认领成功之后任一步失败
（骨架目录或 bootstrap 提交写不出去）由 `clone_claiming` 自己把刚建的 `.arche` 收回去，
所以失败不会留下一个让重跑撞上 `already exists` 的半成品仓库。进程被 kill 时走不到那条回收，
因此认领在 `.arche` 里留下一个租约（`init.lock`）：租约是 OS 锁，随进程结束由内核释放，而
「租约空闲且目录不是建成的仓库（head ref / `index` / `worktree` 三者不全）」正是「认领了却填不满」
的判据——`bootstrap` 先写提交、后写两张表，租约只在整个建立过程结束时才删，所以 kill 落在
「提交已写、表未发布」之间也与落在更早的窗口一样可判。这样的残留不属于任何人，重跑同一个命令会
把它填完（`Initialisation::claim`），`Repository::open` 则把它报成未完成的初始化——不需要人工
`rm -rf .arche`；已经建成过的仓库取下了租约，之后即使丢了 head ref 或丢了表也只按（损坏的）仓库
处理，任何初始化都不会碰它。
`init.lock` 只覆盖「建立」这一段：clone 的传输、分支补齐、ref 指向和评论导入都发生在
`bootstrap` 已经发布仓库之后，那一段留下的目录是 `Occupancy::Repository` 且没有 `init.lock`，
与一个建成的 clone 在磁盘上无法区分——重跑会回 `.arche already exists`，交出一个「远端每个分支
都没有对应 remote-tracking ref」的仓库，而唯一能修它的命令正是被拒掉的那条。所以 clone 另持
自己的租约（`clone.lock`，`CloneLease`），在建立过程发布任何东西之前取到、到整个 clone 结束
才取下：仍持有它的 clone 还在跑（并发重跑回 `already exists`、什么都不删）；它空闲而文件里没有
`finished` 就是被 kill 的 clone 的残留，重跑（`Repository::clone_claiming`）把目录收回再重建；
clone 成功时删除租约（删不掉才把 `finished` 写进留下的文件），所以删除失败留下的租约也不会被读成
残留。这个标记回答的是 clone 而非仓库，所以目录被接管时它必须被取下：`arche init` 填完被 kill 的
clone 的认领、任何命令 `open` 仓库都会清掉一个没人持有的 `clone.lock`
（`forget_clone_leftover`）——否则一次被 kill 的 clone 会让之后每一次正常使用都变成「下次
`arche clone` 可以删掉它」，而 `arche clone` 的目标目录默认就是 `.`。
本地路径的 clone 还先把分支从远端仓库读出来再建
目录：一个写错的 `--branch` 因此什么都不用撤销；复制完记录树之后它按远端仓库的分支集把每个分支的
`refs/heads/<branch>` 与 `refs/remotes/origin/<branch>` 都写出来（只指向 `has_record(Commit)` 成立
的分支，与传输分支同一条规则），否则同一个 clone 的两种传输会对「远端有哪些分支」给出不同答案：
一个远端确实有的分支在本地 clone 里既没有本地分支也没有 remote-tracking ref，`arche checkout` 会
说它不存在，而准备阶段正是靠这条 ref 判断远端有没有该分支。
不带 `--branch` 的 clone 建在远端的 `main` 上：传输的 ref 清单只是一个名字集合，没有「远端当前
在哪个分支」这一项，所以「清单里的第一个」就是「字典序最小的名字」，而 `code/<task-id>` 排在
`main` 前面——一份全新的 Foundry 仓库（`main` 加每个任务一条分支）会被切到某个任务的分支上，
`arche status` 报的是它，随后的 `arche push` 推的也是它（push 只推当前分支），本该进 `main`
的提交因此移动了别人的任务分支。`main` 是 `arche init` 建仓用的分支（`DEFAULT_BRANCH`）、也是
服务端默认保护的集合，所以远端有它时就是答案；远端分支全都不叫 `main` 时仍可 clone，退化成清单
给出的第一个名字。本地路径的分支直接读远端仓库的 `HEAD`（`Repository::current_branch`），它和
远端仓库自己的答案一致。

留在原处的每一条 ref 都由「拿它做决定」的调用方在决定之前补齐，而不是留给后来读它的人：
`arche fetch` 承诺的就是它读到的那份 ref 清单——`agent-runtime` 的准备阶段正是靠
`refs/remotes/origin/<branch>` 在不在判断远端有没有这个分支，在就 checkout 再 pull、不在就
新建分支再 push——所以它把 ref 补到「最后一次读到的那份 ref 清单」所给的 tip 上
（`complete_refs` / `complete_every_branch`）。判断依据是这份清单与磁盘上的 ref 逐分支比对，
而不是「上一次传输报的没带回来的分支」：一次按分支取的传输只移动它自己的 ref，清单里其余分支
既不被指向也不被报告（`publish_and_point_at` 按 `scope` 跳过它们，也就不把它们算进
`FetchTransfer::stale`）；而补齐期间别的客户端新建的分支，又根本不在任何一次传输的「没带回来」
列表里。两者在磁盘上都与「远端没有这个分支」或「远端就是那条旧 ref」分不开，
`agent-runtime` 会因此把一个远端确实有的分支说成不存在（`create_branch = false` 时准备阶段
直接失败，`true` 时拿同名分支去 push、被服务端以 `ref changed` 拒绝），`pull` 会按旧 tip
fast-forward 或 rebase。所以每补一次就按最新的清单重新比对一次，直到清单里每个分支的
remote-tracking ref 都是它给的 tip。

补齐仍然按分支取（上限 `MAX_RELISTS`）：按分支的清单只列这个分支到得了的记录，代价是这个分支
而不是整仓，正是全量清单不按 ref 重取要保住的东西。对端若没有按分支的清单（更老的版本，只会
回全量清单），那它就没有「某个分支」的答案：补的是它唯一会给的答案——把全量清单再走一遍，一次
回答这一次留在原处的全部（而不是每个分支各走一遍，那才是全量清单不按 ref 重取要避免的代价），
同样按 `MAX_RELISTS` 计；走完仍然对不上就报错并把这些分支逐个点名。分支反复移动也收敛到同一个
上限和同一个错误：上限量的是「本客户端为一个分支最多再取几次」，不是对端的分支集合变了几次。
补齐期间远端新建的分支是下一次比对的活儿：它出现在这次补齐读到的 ref 清单里，下一次比对就把它
当成留在原处的分支补掉，每补一次返回的清单又带上这期间新增的分支；所以一个分支最多花
`MAX_RELISTS` 次传输，多出来的代价只来自对端确实又多了分支（其它任务在 `checkout -b` + push），
而不是把「对端在变」记成「这次补齐失败了」——那会让一个每个分支都补得上的 fetch 在一个共享远端上
失败，并把下一次传输本来带得回来的分支说成「没带回来」。

一次补齐整体也有预算（`MAX_COMPLETION_GROWTH`）：按分支的预算说的是「一个分支最多再取几次」，
它不能界定整次补齐跑多久，因为补齐的工作清单就是对端最近一次回答的 ref 清单，而对端每回答一次
就可以多出一个没补过的分支名，于是列表比补齐消耗得还快。所以整次补齐的上界是「首份 ref 清单
给出的分支」加上一个固定余量：前者必须按分支数给（一次没带齐的传输会把清单里每个分支都记为留在
原处，一次补齐可能要补完整个分支集合），后者是补齐期间被别处创建或移动的分支——它远大于一次
补齐实际会遇到的并发（每次补齐都是一次完整传输：ref 清单、分支清单、记录、指向 ref），而一个
一直这样命名分支的远端不是「很忙」而是不会停下来。预算用尽时整次传输失败并点名仍未补齐的分支，
而不是让 `fetch` / `clone` 永不返回（`clone` 不返回也就不会回收它建出来的目录）。重跑从一份
已经不含被回收名字的清单开始，所以「补齐期间跑了一次 `gc`」这种用尽预算的情形下一次就收敛。

`clone` 用的是同一套补齐（`complete_every_branch`）：建仓的分支被带回来之后，其余分支同样在把
仓库建在这些 ref 之上以前补齐——新目录里没有 `refs/remotes/origin/<branch>`、也不在本地分支
里，与「远端没有这个分支」再也分不开，`arche checkout <branch>` 会把一个远端确实有的分支说成
不存在，而 clone 已经结束，没有别的传输会纠正它。`pull` 与 `pull --discard`
在把 ref 当成远端 tip 之前做同一件事（`transfer_carrying`），只是只补自己读的那一个分支：
`pull` 否则会在本地 head 恰好等于那条旧 ref 时报「已同步」、或 fast-forward / rebase 到一个
远端已经不在的提交上，`pull --discard` 否则会把本地分支、index 和 worktree 重置过去。
对端没有按分支清单时，`pull` 这一侧同样是「再走一遍全量清单」，而不是把一次走查的不完整当成
不可读：那条路上别人的分支被 gc 收掉会让整份清单的 `complete` 置假，与 `arche fetch` 在同一
时刻的选择相反，短暂失败却提示「分支在每次传输里都在动」。`pull --discard` 的传输本身
也按分支取：它只读一条 ref、只移动一个分支，而全量清单的 `complete` 回答的是整仓——别的分支
（或已删分支）被 gc 收掉会让它置假，从而拒绝一次它本来做得成的重置，还要为一个分支的重置付
整仓的传输代价。

「这次传输要不要取记录清单」也不靠预先遍历历史来判断，而是直接取这份清单：要比对的就是远端
为分支列出的名字（`Repository::branch_record_files`：父链上每个提交、每个提交快照里的每个
object、以及 symbol 记录），客户端走一遍清单、只请求本地没有的名字。清单之外只提前判断
「远端 ref 清单根本没有这个分支」：本地新建、还没 push 的分支没有记录要取，问它的清单会把
一次 `pull` 变成整仓传输。已经同步的 `pull` 因此是每个列出的名字一次 stat，而不是「读每个
提交再查它快照的每个条目」——快照条目在多个提交之间重复，那种做法的重复量没有上界；清单同时
也是唯一能发现「某个祖先丢了记录」的集合，丢掉的记录会在下一次 `pull` 被请求回来。

ref 清单同时也是「远端还有哪些分支」的唯一来源：远端删掉的分支（Foundry 每次合并后都会删）
意味着本地不能再保留 `refs/remotes/origin/<branch>`——push 把这条 ref 当作「远端分支必须
还是这个值」的 expected 发给服务端（`build_push_bundle`），服务端严格比较，`force` 也不跳过，
所以过期的 ref 会让这个分支之后每次 push 都失败，而错误提示的 `arche pull` 只移动清单里
仍然存在的分支，永远修不上。因此读取 ref 清单的传输会把清单不再列出的分支的 remote-tracking
ref 删掉（`prune_remote_refs`，HTTP、SSH、本地传输同一规则）；之后下一次 `pull` 把该分支
当作「远端没有」，`push` 以 expected 为空重新创建它。

`pull --discard` 对这样的分支没有可回到
的远程 tip：命令失败并说明是哪个分支、本地分支、index 和 worktree 保持不变（而不是把「ref
不存在」当成读失败，也不是退出码 0 却什么都没做——退出码是它唯一的调用方
`agent-runtime` 的准备阶段用来判断「工作区已经回到远端」的通道，一个什么都没做的成功会让
准备阶段把一份 pull 不下来的工作区交给 agent）。（「ref 存在，但这次传输没有把它指向远端
tip」是另一件答案，见上面的 `FetchTransfer::stale`：那种情况下 `pull --discard` 同样失败，
而不是重置到旧值。）

这条 ref 也是 push 自己的记录：push 是唯一移动远端分支、却不是一次传输的操作，所以它把
`refs/remotes/origin/<branch>` 写成这次发布的 tip（`record_pushed_refs`，HTTP、SSH、本地
传输同一规则）。不写的话这条 ref 只由 clone/fetch/pull 更新，push 之后仍停在自己 push 之前
的值：分支自己的移动被读成「别的客户端动了它」，同一工作区连续两次 push（Foundry 一个评审轮
每个阶段都会 push 一次，中间没有 fetch）第二次必被服务端以 `ref ... changed` 拒绝，错误里
提示的 `arche pull` 之所以能修好，只是因为它顺手 fetch 更新了这条 ref；分支已经落地而评论那
一步失败的 push 也一样，重试永远失败。写这条 ref 的时机就是「分支已经在远端」这一刻：服务端
一次事务应用整个 bundle 的 ref 命令，非 2xx 表示一条都没落地，成功即对端到了那份 `new`，所以
它写在评论上传之前。这条写入与「一次传输把 ref 清单落到 `refs/remotes/origin/*`」是同一类事实，
所以它也在同一把锁（`.arche/remotes.lock`）里完成：否则一次并发的 fetch/pull 可以用它先读到的
旧清单把 push 刚记录的 tip 覆盖回 push 之前的值，或在清单不含该分支时把这条 ref prune 掉——结果
正是这一轮要修的那个 409。


删除也是「用一份清单写一批 ref」的操作，所以「读 ref 清单 + 按它写 `refs/remotes/origin/*`
（指向与删除）」是一次传输里的同一步（`.arche/remotes.lock`，`Repository::lock_remote_refs`）。
不加这一步的话，两个并发传输会按时间交错：A 读完清单（此时远端还没有 `feature`）→ 别的客户端
创建 `feature`，B 读到含 `feature` 的清单并把 `refs/remotes/origin/feature` 写出来 → A 用自己
那份旧清单 prune，把 B 刚写的 ref 删掉；A 的 `complete_refs` 也按同一份旧清单判断，不会把它补
回来。后果正是上面说的那种：`agent-runtime` 的准备阶段用 `test -f
.arche/refs/remotes/origin/<branch>` 判断远端有没有这个分支，会认为远端没有（`create_branch`
为假时报「remote branch ... does not exist」，为真时以 expected 为空 push 被服务端拒绝）；
`arche checkout <branch>` 报分支不存在。锁只覆盖这一步（一次 ref 清单请求 + 本地几次 ref 写），
本地 ref 的编辑（`update_ref_checked`、`branch_create`）与远端分支集无关，不排在它后面。

查询串里的值按百分号编码传输：分支名里 `&`、`=`、`#`、`%` 都是合法字符（
`validate_branch_name` 不拒绝它们），直接拼进 `?branch=` 会让请求问到另一个分支、
丢掉后面的参数、或被当成 fragment 而服务端根本收不到。`GET /files?branch=a%26b`
问的是分支 `a&b`，服务端解码后再与仓库里的分支比较（`encode_query_value` /
`decode_query_value`，`?push=`、`POST /repos?name=&source=` 同规则）。游标是服务端
自己列出的记录名（只有十六进制与 `/`），按原样回传，所以不编码它的对端仍然可用。

服务端为「此刻忙、请求本身没问题」给出的 `503` 在客户端有消费方。三个来源都是服务端的状态并且都在
请求被服务**之前**写答案：没有空闲连接槽（`refuse_connection`，请求还没读）、进程 body 预算满
（`MAX_IN_FLIGHT_BODIES`，body 还没取）、push 会话表满（`TooManySessions`，会话还没开）。所以一个
`503` 等于「这个请求什么都没做，可以原样再发一次」，`arche-client` 的 HTTP 传输就按这句话做：同一个
请求有界重试（`BUSY_ATTEMPTS` = 5 次，间隔 200 ms 起每次加倍，合共约 3 秒），每次发送前用
`RequestBuilder::try_clone` 留下副本——一次 `POST /push` 的 bundle 与 `PUT /comments` 的整张表都是字节
向量，克隆只多一次引用，不会复制内容。重试用尽时给出的是 `ServerBusy`（`push: the server was busy
(too many connections); it answered HTTP 503 to all 5 attempts and is asking to be tried again - run the
command again`）：它把「忙，可以再跑一次」与「坏了」分开，因为下游（Foundry 的准备/提交阶段）唯一能做的
就是重跑这条命令。没有这一步的话，一次 `arche fetch` / `arche push` 在服务端处于上述容量状态时整次
失败，而服务端给出的语义是「过一会儿再来」——`FetchStaging` 被丢弃、已取到的记录下次重取，`push` 直接
报一个和故障分不开的错误。

等待只花在锁外面。传输的最后一步「读远端 ref 清单并写出它蕴含的 refs」在 `.arche/remotes.lock` 里
（`Repository::lock_remote_refs`），而表满/槽满/预算满都是对端决定的等待：如果重试的睡眠落在锁内，同一
工作区里下一次 `fetch`/`pull`/`push` 就要为一个与自己无关的对端忙等几秒，锁的持有时长由对端的重试时间
表决定。所以读 ref 清单的那条路不做「五次尝试一口气发完」：每次尝试是「拿锁 → 发**一次**请求 → 交回
锁」，两次尝试之间的等待在锁外（`retry_while_busy` 把等待放在 `attempt` 返回之后，`refs_under_lock`
把锁做成 `attempt` 的局部值），锁的等待者等到的是一个 ref 请求，而不是约 3 秒的重试。锁外的请求（清单
分页、记录、source、comments、push、bundle 里的 refs）照旧整体重试：它们不持有任何本工作区要等的锁。

同一个判据也管「失败应答的正文」：非 2xx 的正文是失败的那句话（拼错的 remote、没建完的初始化都对
得上），但读它同样是对端决定的等待——一个发完状态行就停住的对端会让这次读一直等到客户端超时。所以
正文只在**锁外**的那次读里读（`Transport::refs` 的 `Failure::Explained`，一次传输的第一次 ref 清单，
也是拼错 remote 唯一会被报出来的位置），锁内的那次（`Failure::Status`）只报状态。锁内那次读永远在
第一次读成功之后才发生，所以这样省掉的等待没有丢掉任何一次诊断。

### 14.3 PUSH2

- 一次上传缺失对象、符号、提交和 ref 命令；
- bundle 的内容是「本次发布的提交可达的 commit/object + 全部符号」，并按名字逐条读取
  （`Repository::record_bytes`，loose 与 pack 内记录同一个名字）：一次 push 的代价是它带的
  差量，不是仓库的规模。列记录树、把每个 pack 整包 decode 一遍再过滤的写法（本次改动之前）
  在第一次 push 之后每次都要读完整份记录存储，峰值内存约为两倍包大小加 bundle；
- 符号集合是仓库级的：`Repository::symbol_record_listing` 与清单共用同一份缓存，push 不再
  自己扫一遍符号存储；
- bundle 先进入 `incoming/` quarantine；
- 校验 hash、路径、对象闭包、ref expected-old；一条 ref 只能移到「本仓库能完整服务」的
  提交上：链上的每个 commit 与它快照里的每个 object 都能读回、名字与内容一致，object 记录
  写下的每个符号（`Object::symbols()`）也能读回且名字与内容一致——记录名与它的内容一致
  并不能说明记录内部命名的符号存在，而缺一条符号就让这个分支上所有按 qname 的读取失败，
  且 ref 让 `gc` 永远保留它；
- 这条链的校验止于「这次更新带来的部分」，而边界按 ref 已有的值还是按本仓库已经服务的提交
  来定：ref 有值时是它当时的值（push 上传的提交正是到它为止，下面都是本仓库自己的过去），
  新建分支时是本仓库**已经服务**的提交（`Repository::served_commits`）——每个分支 ref 名字
  的这个提交，以及沿 `parent` 走到它下面的每一个提交（分支共享历史，这些提交在某个分支第一
  次到达它们时已校验过），所以从别的 tip 现拉的、或从 fork 上次见到的基点拉的、或从过期的
  origin ref 拉的分支，都只校验它自己新增的提交，而不是从新提交一路读到根提交。否则每个新
  分支的第一次 push 都要在 `refs.lock` 里把整条历史逐记录校验一遍，历史深过
  `MAX_ANCESTRY_DEPTH` 的仓库再也建不出分支，「旧版本写下的、本版本没校验过的记录」也会让
  新建分支被永久拒绝。这份集合只读 `refs/heads`（远端跟踪 ref 是别的仓库的分支，不是本仓库
  的历史），并且只收「本仓库服务得了的提交」：名字与内容一致（`Repository::serves_record`，
  pack 里是按索引查名，loose 是读一遍记录——索引之所以能回答「这个名字下的字节就是这条提交」，
  是因为整包落地前已按索引逐条校验过 payload（`pack::check_records`），所以「按名字查索引」与
  「读一遍记录」在这里是同一个判断），parent 从记录的定长前缀里取（`Commit::parent_of`，
  magic + 版本 + parent），不读快照、不读对象符号，所以它的代价是「每条走过的提交一次
  『名字对内容』的判定加一次前缀读」，而它只在一个 ref 更新没有值可停时算一次（一次事务里的
  多个 ref 共用，且 walk 借用这份集合而不是每个 ref 复制一份）。停点是被 walk 跳过、不再读的提交，
  所以停点只能是服务得了的提交：读不出来的
  分支 ref 让集合变小、让那次 walk 多读一点本仓库的历史，而不是让仓库再也建不出分支——这是它
  与清单读取（严格，`refs_under`）的区别；读不出来、或者名字与内容不符的提交不进集合，walk
  会走到它并失败，这次更新按现有错误被拒绝（`check_commit_served` 也把 commit 记录按名字
  校验，所以链上任何一条记录名不符实都是拒绝，而不只是被当作基点的那一个）——出问题的只是
  那个提交本身；
- 缺口（一个记录不是它名字所指的提交）既排除它自己，也结束这条链：提交的 parent 是记录里的
  一个字段，而名不符实的记录可以指向任意 parent——被拒绝的 push 发布过、没有被任何 ref 命名、
  快照从未校验的提交，正是由这样的记录指到的。停点是被 walk 跳过、不再读的提交，所以从那样的
  parent 继续走，会把「谁都没校验过」的提存放进「本仓库自己的过去」，之后建在它上面的分支直接
  通过、ref 被移到一个没人读过的历史上——这正是这条检查存在的理由。所以链在缺口处停下：建在缺口
  下面的分支（fork 上次见到的基点、`arche branch create` 用的旧提交、clone 时的那个提交）会把
  缺口以下那段重读一遍（深到一定程度被 `MAX_ANCESTRY_DEPTH` 拒），而不是被认成本仓库的过去；
  这只会影响「已服务的历史里有一条坏记录」的仓库，且只影响那条记录以下的部分——记录坏了之后，
  它是唯一说得出下面是什么的东西，而它已经不是那条提交的记录。链在「这里没有东西说得出下面
  是什么」时同样停下：记录不在、短于一条 commit 的开头、或开头不是本版本读得了的 commit；
- 在 `flock` 保护的 ref 临界区发布并原子更新 ref；
- 「提交一次 push」只有一份实现（`arche_server::Push::commit`）：判定分支保护规则、发布
  staging 区的记录、移动 ref、成功后 repack，都在同一处，四个入口（HTTP `PUT /refs`、
  `POST /push`、stdio `REFSET`、`BUNDLE`）只是把客户端发来的东西解成同一种值、再把结果编码
  回去。ref 行的判定（跳过不是 ref 行的行、校验分支名、单行长度）也只有一份（`RefUpdates`），而
  「一次 push 能带多少条 ref」对两种装帧是同一个答案（`protocol::MAX_REF_UPDATES`）：ref 行按它
  停止读入，bundle 在 `decode_bundle` 里按它拒收（连容量都不分配），`Push::commit`——四个入口共同的
  那一处——再按它拒绝任何漏过去的 push。受保护分支的判定是 push 值的一部分（`PushPolicy::check`，在
  `Push::commit` 里第一个跑，先于任何记录被发布），两条传输的差别只有「谁在推」这一个输入：
  HTTP 从请求的 bearer token 读，stdio 从启动进程的 `StdioIdentity` 读。所以同一个 ref 更新
  不论从 HTTP 还是 SSH 到达都由同一条规则判定，「HTTP 上是事务、stdio 上不是」或「一种传输
  409、另一种 500」这类不一致没有第二个地方可以产生；
- 拒绝了分支保护的错误有自己的类型（`ProtectedBranch`）：HTTP 回 `403`，push 的其他拒绝回
  `409`，stdio 把同一个句子写进唯一的 `ERR` 帧，所以两种传输不会对「这一次是不是分支保护
  拒绝」给出不同答案；
- 失败不改变可见分支；SSH 返回 `ERR <原因>`，客户端显示原因；
- ref CAS 失败（远端分支已变化）时提示先 `arche pull` 再重试；
- 非 force 要求 fast-forward；
- 管理员可移动受保护分支（HTTP 携带 admin token；SSH 会话由 forced command 以 `--admin` 启动），
  普通客户端在两条传输上都被拒成同一句话；
- 仓库元数据（`.arche/config`）不进入 push：它由服务端 `bootstrap` 与客户端的
  `set_source_url` 各自写，不是仓库内容的一部分（§14.5）。历史上这里写的是 `repo.toml`，
  实现里没有这个文件。

### 14.4 认证

- HTTP：Bearer token；控制平面使用 admin token；智能体不使用 bearer token；
- SSH：使用宿主 sshd 和服务账户 `foundry-arche`；
- SSH 会话的身份由启动它的进程决定，不由客户端命令决定：`/usr/local/bin/foundry-arche-stdio`
  对普通 key 启动 `arche serve --stdio --root ...`（`StdioIdentity::Client`，受保护分支只读），
  对 admin key 再加上 `--admin`（`StdioIdentity::Admin`）。客户端发来的 `SSH_ORIGINAL_COMMAND`
  只用来选仓库，不能给自己加 `--admin`——能自名的 admin 等于没有保护；
- 客户端与 wrapper 对这条命令的形态只有一份契约，两侧都必须按它写：客户端发
  `arche serve --stdio --root <path>`，`<path>` 作为**一个参数原样**送出、不加任何引用
  （`crates/arche-client/src/transport/ssh.rs` 的 `ssh_command_args`）；路径含壳层会动作的字符
  （`'` `"` `\` `;` `$` 反引号 `&` `|` `<` `>` `(` `)` `*` `?` `[` `]` `{` `}` `#`）或控制字节时，
  客户端在本地拒绝并点名该字符（`remote_root_arg`），空格放行（`install.sh` 接受带空格的仓库根）。
  wrapper 从 `SSH_ORIGINAL_COMMAND` 取 `arche serve --stdio --root ` 之后的**全部字节**作为路径，
  与这把 key 的仓库逐字节比较：不切词、不解析引号、不展开通配。所以带引号的 `'/srv/arche/project-a'`
  与 `project-a` 不是同一个值，会被判成 `repository not allowed`（退出码 77）——这是客户端永不发送的
  形态；`deploy/tests/arche-stdio-args.sh` 把这几条规则（含 `;` 与反引号不被当成命令执行）钉在
  wrapper 上，`crates/arche-client/tests/ssh_transport.rs` 用一个假 `ssh` 记录客户端实发的参数并断言
  `--root` 就是仓库绝对路径，两侧因此不能各自漂移；
- 智能体通过 `AuthorizedKeysCommand` 读取授权 key；授权来源有两种，**一条宿主上只有一种是活的**：
  映射模式（`/etc/arche/keys`，`deploy/sshd_config.example`）和 Foundry 模式（控制平面那份
  `authorized_keys` 作为第四个参数，`deploy/install-sshd.sh`）。`sshd` 对 `Match` 块里的每个
  参数只取读到的第一份，所以两份配置都在时只有字典序靠前的那份生效——`install-sshd.sh` 因此在
  已有别的配置点名该命令时拒绝安装（退出码 65），`install.sh` 结束时报告生效的是哪一份；
  第四个参数那条出口不读 `/etc/arche/keys`，文件里留有条目时在 auth 日志里点明「不被读取」，
  而不是让运维加了一把永远不会被读的 key；`sshd -t` 只解析主配置和它 `Include` 的内容，drop-in
  只有在主配置 `Include` 了该目录时才是配置的一部分，所以判定「哪一份生效」不能看文件内容：两个
  脚本都用 `sshd -T -C user=foundry-arche` 读回 sshd 的有效配置——`install-sshd.sh` 在它不是
  自己写出的那条时删掉 drop-in、不 reload 并以退出码 65 结束（区分「主配置没有 `Include`」与
  「别的文件先生效」），`install.sh` 的报告按参数形态逐条说明服务哪份来源（`%u %t %k`、`%u %t %k
  <file>`、旧 `%u %k <file>`），对认不出的形态不断言来源；
- 两个授权来源都必须是**文件本身**：`test -r` 对目录同样为真，而映射文件是按重定向读、第四个参数
  是用 `cat` 输出，对目录都会以非 0 退出且 stderr 被 sshd 丢弃——安装报告成功、`sshd -T` 也比对
  一致（它比的是参数字符串），但每次登录都被拒且宿主侧没有任何记录。所以 `install-sshd.sh` 在写
  drop-in 之前要求第四个参数是存在的普通文件（退出码 64），`foundry-arche-authorized-keys` 对两个
  来源各自先判「存在且是普通文件」，不满足时在 auth 日志里点名那个路径；
- 两条出口都只服务服务账户：`%u` 是正在登录的账户，脚本打印的每一行都是**该账户**的授权 key，
  forced command 也以该账户身份执行。所以账户判断放在读任何来源之前（不是只有映射模式判），
  指令被写在 `Match User foundry-arche` 之外时，控制平面那份 key 不会成为别的本地账户（含 `root`）
  的登录 key——`root` 登录会让 forced command 以 root 打开仓库，绕开「仓库只由服务账户写」的
  隔离；判账户之前先判调用形态：占位符写错时 `$1` 拿到的是算法名或公钥 blob（`%t %k <file>`、
  `%k <file>`、什么都没传），那时日志说的是「参数里的 `%u` 缺了」，而不是把这类配错归成「指令
  没写在 `Match` 块里」；
- forced command 的签名是 `<repos-root> <repo> [mode]`（`deploy/foundry-arche-stdio` 的前三个参数，
  §14.2 的 `arche serve --stdio --root "$repos_root/$allowed_repo"` 就由它们决定）：

```text
/usr/local/bin/foundry-arche-stdio <repos-root> <repo> [admin]
```

- `<repos-root>` 是仓库根、`<repo>` 是这把 key 唯一被授权的仓库（客户端请求的路径只能在这个
  仓库之内，和 §14.2 的 `--root` 是同一条路径）；Foundry 写出的行形如
  `command="/usr/local/bin/foundry-arche-stdio '/srv/arche' 'project-a'"`；
- 第三个参数是 `admin` 时，这把 key 是管理员，wrapper 为它启动的 stdio 会话加上 `--admin`；
  省略时是普通 key（`StdioIdentity::Client`）；
- admin 名单是宿主侧的策略，由写 `authorized_keys` 的一方决定，不由客户端决定。Foundry 的部署里
  每一行 key 都由控制平面从数据库整份重写，所以管理员身份来自宿主侧的账户名单
  `~/.foundry/arche-sshd/admins`（每行一个 account id）：控制平面为名单里的账户写出带 `admin`
  的那一行，改完不需要手改 `authorized_keys`——手改也不是办法，它会被下一次重写覆盖
  （`docs/operations/runbook.md`）。宿主自己维护 key 列表时同理：能决定第三参数的只有写这份列表的
  人——`deploy/foundry-arche-authorized-keys` 读取的 `/etc/arche/keys` 就是以行的第四段表达这个
  决定（`算法 blob 仓库 [admin]`），所以 standalone 部署不会因为「没有地方写 admin」而只能只读；
- `<repos-root>` 与「仓库实际放在哪」必须是同一个根：`sshd` 启动 `AuthorizedKeysCommand` 时带的
  是 sshd 进程自己的环境，没有按次传参的机制，所以 `deploy/install.sh` 把安装时给的根（要求绝对路径，
  按 `pwd -P` 规范化成真实目录后）写进 `/etc/arche/repos-root`，`foundry-arche-authorized-keys`
  从那里读回它（`ARCHE_REPOS_ROOT` 作为进程级覆盖），forced command 因此不会指向一个安装时并不存在的
  默认根；这条契约两侧都要成立，因为「交给另一个进程的值」是规范化后的那个：`install.sh` 的
  绝对路径/无引号/无反斜杠/无回车/无换行校验对**参数**和 `pwd -P` 之后的真实路径各做一次（符号链接
  可以指向一个名字不合规的目录），读侧只对拼写做同一条检查（绝对路径），不合规时点名它是从
  `ARCHE_REPOS_ROOT` 还是 `/etc/arche/repos-root` 读到的——相对拼写会以服务账户的工作目录为基准
  解析成另一个根，而读侧不能去 stat 仓库（见下一条）；
- 记录文件存在却读不出根（空文件、只有换行、不可读）是「记录损坏」，不是「这台宿主没装过」：读侧
  点名文件报错并拒绝输出授权行，内置默认 `/srv/arche` 只用于记录文件不存在的情形——否则写侧记的根
  和读侧用的根会不一致，而运维从日志里也看不出「记录被清空」。写侧因此用「临时文件 + rename」落盘
  （与 `util::write_atomic` 同法），一次失败的写不会把上一次的值截成空。这条 fail-closed 判据只落在
  **消费这个值的路径**上，即脚本的映射模式：同一脚本还有两个出口不读它——控制平面用第四个参数传进来
  的 `authorized_keys`，以及旧的 `%u %k <file>` 兼容出口——两者输出的都是别人已经写好的行（根写在
  每行 forced command 里），把「记录损坏」做成所有调用的公共前缀会把一条本来正常的 Foundry 登录整体
  拒掉，而那个记录在这类宿主上往往只是安装遗留（另一处根，或对 `AuthorizedKeysCommandUser` 不可读）；
- 两个按行读的文件（`/etc/arche/repos-root` 与映射文件）在读入时去掉行尾的 `\r`：CRLF 保存的文件
  里的 `\r` 是行尾而不是值的一部分，留下它会让 forced command 带上一个看不见的字符，会话每次都被
  判成「不是这把 key 的仓库」而脚本不报任何错；
- 「这个目录能不能当仓库用」由 `foundry-arche-stdio` 在 `arche serve` 之前判定（`.arche` 是否存在，
  与控制平面写 key 行前的判定一致），不由 key 脚本判：`AuthorizedKeysCommandUser` 是低权限账户，
  仓库却属于服务账户，以它的身份 stat 同一路径的结论不成立——正确部署上也会判成不可见，从而把全部
  登录拒掉。判定放在消费者这一侧才会用对身份；失败信息同时写两处：stderr 走会话通道到客户端，
  再用 `logger -t foundry-arche-stdio -p auth.warning` 记入 auth 日志——它是认证之后的会话命令，
  sshd 不会把它的输出写进 syslog，不显式 `logger` 的话宿主侧一条都查不到。同一个理由要求失败
  不只覆盖 wrapper 自己的检查：`arche serve` 作为子进程运行（不用 `exec` 换掉 shell），它以非零码
  结束时再记一条带退出码与仓库路径的行，否则「仓库打不开」（ACL 被改、仓库格式比二进制新）
  这类发生在 wrapper 之后的失败仍然只在客户端可见；
- auth 日志是宿主侧的判定证据，所以写进去的一条必须是宿主写下的一行：消息里由客户端决定的字节
  （`SSH_ORIGINAL_COMMAND`、它请求的路径）在打印/记录前把 `\r`、`\n`、`\t` 换成空格、丢掉其余
  控制字符并限长（与 `crates/arche-server/src/stdio.rs` 对客户端消息的处理一致）——否则持有一把
  合法 key 的客户端可以用换行在 auth 日志里插入一条伪造的拒绝记录，或用回车在终端里覆盖前一
  段文字，或持续灌入内容；
- forced command 里 `<repos-root>` 与 `<repo>` 都按壳层单词引用（`'<repos-root>' '<repo>'`），
  与控制平面写出的行一致：这条 command 由账户 shell 执行，参数边界必须由产生方钉住，而不是依赖
  路径里不出现空白；含单引号、双引号、反斜杠、回车或换行的路径在两个产生方都被拒绝，而不是写出一条会被
  切分（或断成两行、被 CR 覆盖）的行；
- 没有 admin 身份的 SSH 会话改不了受保护分支（`PushPolicy`，§14.3）。控制平面自己不需要它：
  它通过本地路径直接改仓库，不经过两条传输；
- 只允许指定仓库；
- 仓库 ACL 使用 POSIX ACL 和 `umask 0002`；
- 客户端使用 host known_hosts；
- `.arche/config` 在工作区创建/刷新时从凭证 URL 更新，避免旧 remote 残留。

### 14.5 仓库元数据（`.arche/config`）

历史上这里描述的是一个 `repo.toml`；实现里没有这个文件，仓库元数据只存在 `.arche/config`：

- 服务端建库时写入（`Repository::bootstrap` 写 `config` 与 `HEAD`）；
- 客户端 `clone` 后由 `set_source_url` 写入 `source=`，`fetch`/`pull` 读它；
- 只包含 remote、源码 URL（`source=`）与对象格式，没有别的字段；
- 客户端可以修改它自己的 `source=`（换一个源码仓库是合法操作）。

## 15. 搜索与查询

`arche search` 的实际参数（`crates/arche/src/main.rs` 的 `Command::Search`）：

```bash
arche search [QUERY] [--kind <kind>]... [--has-design] [--text <text>]
```

- `QUERY` 匹配 qname 与 name；
- `--kind` 可按对象类型过滤，可重复；
- `--has-design` 只保留至少一个文档字段非空的对象；
- `--text` 匹配文档内容；它是与 `QUERY`/`--kind`/`--has-design` 并列的过滤条件，
  四个条件同时生效（`Repository::search` 一次应用全部条件）。

**尚未实现**的参数：`--namespace`、`--file`、`--module`、`--requirement`、`--concept`、
`--format`、`--ignore-case`、`--staged`。真需要按子树过滤时用 `arche show <qname> --recursive`
或 `arche show --ref <staged 或分支>`。

`arche ls` 不接受任何参数，只列出全部对象 qname：

```bash
arche ls
```

`--technical`/`--requirements`/`--concepts`/`--documents`/`--design` 都不存在；
按空间浏览用 `arche show technical`、`arche show requirement`、`arche show concept`。
文档搜索用 `arche search --text`，不再有 `documents` 树。

## 16. 校验

`arche check` 有两个空间参数，都没有第三个：

```bash
arche check                     # 需求空间（缺省）与交互空间（--require-ui-mockups 时）
arche check requirement         # 需求空间：用户、故事、系统、模块、功能
arche check interaction         # 交互空间：系统、界面、元素、Flow
arche check --require-ui-mockups  # 需求空间 + 交互空间（含 mockup 要求）
```

**技术空间没有检查器**：`arche check technical` 是 clap 的 invalid value（`CheckSpace`
只有 `Requirement` 与 `Interaction`），下面这些规则目前**没有被任何入口执行**，不要当成
现有能力：qname 唯一、文件/命名空间/模块引用存在、方法签名不可变、Part 的行范围、
object hash 与记录键一致、依赖目标存在、继承/接口/混入/extends/on 成环、结构关系计入
显式依赖、字段目标类型符合 schema。`docs/domain` 与 §23.2 的「剩余工作」同样记着这一点。

结构归属（对象挂在哪个父对象下）另有一个入口，它只做成员关系：

```bash
arche structure check     # 成员清单与父对象的对应关系；不检查字段与引用
```

`arche check requirement` 实际执行的规则见 `crates/arche-core/src/requirement_check.rs`
（必填字段、类型、列表非空、引用指向正确种类、protagonist 不在 supporters 中……），
`arche check interaction` 的规则见 `check_interaction_space`（父对象类型、容器与 medium 的匹配、
一个需求系统只对应一个交互系统、交互系统名与需求系统同名、entry 存在且是本系统的交互对象、
elements 非空且都是本系统的交互对象、mockup topic 有图、flow 目录成环……）。**qname 段结构不在其中**：
`create` 生成的是 `interaction/system/<s>/<kind>/<name>` 一类形状，但从对端 push 进来的对象集只受记录
校验（名字↔内容），`arche check` 不会因为它把 `panel` 放在 `command` 下或让子命令多一层而报诊断
（见 §23.2 D）。
有诊断时两者都以非零退出（`<n> problems found`），成功时无输出。

## 17. CLI

v2 保留 v1 的命令组，替换文档命令的内部模型。

### 17.1 仓库和分支

```bash
arche init
arche clone     # 从远程继承已记录的源码 Git URL，--source 仅用于覆盖
arche push
arche fetch
arche pull
arche remote add/show
arche checkout
arche checkout -b
arche branch delete
arche log
arche show
```

`arche log --limit <n>` 的 `<n>` 限的是**遍历**而不是输出：只要前 n 条就结束，第 n 条之后的
父链既不打开也不解码（`Ancestry::at_most`），所以历史多长都不影响 `arche log --limit 1` 的
代价，也不会在历史超过 `MAX_ANCESTRY_DEPTH` 时失败——把「一次请求最多读多少」施加到一条
本就只需要 tip 的请求上，只会让健康检查把活得好好的仓库判成不可读。

### 17.2 对象

```bash
arche create <kind> --name <name> [options]
arche update <qname> [与 create 相同的字段选项]
arche rm <qname>
arche show <qname> [--format text|json|md] [--recursive] [--with-qname] [--ref <rev>]
arche ls
arche search [QUERY] [--kind <kind>]... [--has-design] [--text <text>]
arche upload <qname> --field <field> --file <png> [--title <title>]
arche download <qname> --file <path>
```

`--recursive` 只与 `--format md` 连用，把整棵子树渲染成一个 Markdown 文档；
`--with-qname` 在每个字段和文档段落前附加 qname，不替换原标题。

`kind` 使用 v2 类型名，例如：

```text
technical-system
technical-module
technical-class
technical-method
requirement-system
requirement-function
```

概念不是 `arche create` 的 kind：它只有 `arche concept create`（以及 `arche concept mkdir`、
`arche concept list`）这一条入口，`arche create concept` 会以 `unsupported object kind` 失败。
交互空间的 kind（`interaction-system`、`interaction-flow`、`interaction-flow-directory` 与
各种 `interaction-<kind>` 元素）同样可以由 `arche create` 创建。

### 17.3 文档内容

文档字段通过 `arche update <qname> --json <file|->` 写入，字段类型仍使用
`DocumentText`、`DocumentList`、`DocumentParagraphList` 等。`arche search --text
<pattern>` 搜索文档内容，`arche check` 校验文档和对象。批量写入使用
`arche batch --json <path>`。

### 17.4 结构

`StructureCommand` 只有四个子命令：

```bash
arche structure assign <qname> --parent <system|module|layer>
arche structure list
arche structure unassigned
arche structure check
```

`init`、`system create`、`module create`、`layer create`、`layer set/rm` 都不存在；
建对象用 `arche create technical-system|technical-module|technical-layer --parent ...`。

### 17.5 需求

需求对象用统一的 `arche create` 创建（`requirement-user`、`requirement-story`、
`requirement-system`、`requirement-module`、`requirement-function`），
`RequirementCommand` 只剩列表：

```bash
arche requirement list [--kind <kind>]
```

`arche requirement init/show/check` 与 `arche requirement interaction create` 都不存在：
读取用 `arche show`，校验用 `arche check requirement`。隐藏的 `arche requirement create`
是 v1 遗留入口，只保留给老脚本，新写法见 `arche create requirement-*`。

### 17.6 概念

已实现的子命令只有 `mkdir`、`create`、`list`（`crates/arche/src/main.rs` 的 `ConceptCommand`）：

```bash
arche concept mkdir concept/domain/<dir>
arche concept create concept/domain/<dir>/<name> --name "<display name>" --explanation "<一段文字>"
arche concept create concept/requirement/<dir>/<name> --name "..." --explanation "..."
arche concept create concept/technical/<dir>/<name> --name "..." --explanation "..."
arche concept list
```

- `--name` 是**展示名称**（`Concept.display_name`），不是 qname 的本地 key；本地 key 永远是
  qname 的最后一段，没有单独的参数；
- `--explanation` 是必需的一个字符串，存成单段 `ParagraphList`，不接受 JSON 数组；
- 没有 `--summary`。

以下命令**尚未实现**（`arche concept set/show/ls/mv/rm`、`feature add/rm`、
`relation add/rm`、`alias add/rm`、`check` 都不存在，照抄会以 clap 的
`unrecognized subcommand` 失败）。概念的关系用 `explanation` 的文字表达，见 §10.3。
读取概念用通用的 `arche show <qname> --format text|json|md`。

### 17.7 评论

```bash
arche comment add <target> <text|->
arche comment resolve <id> --conclusion <text|-> --agent <agent>
arche comment list [<target>] [--subtree] [--open] [--cleared]
arche comment clear [<target>] [--agent <agent>]
arche comment restore <id> [--agent <agent>]
```

- 每行输出 `{id}\t{state}\t{target}\t{body}`，`id` 是评论存储的自增 `u64`（不是 UUID），
  `resolve`/`restore` 接受的就是这个数字；
- `add` 的正文与 `resolve` 的结论可以写成 `-` 从 stdin 读：正文来自源码、议题或别的评论时
  常含 `'`，拼进单引号参数会在第一个引号处截断命令，剩下的文字被 shell 当成语法执行。
  用带引号的 heredoc：`arche comment add <qname> - <<'EOF'` + 正文 + `EOF`；
- `comment list` 没有 `--format`：它只有一种文本输出（`CommentCommand::List`）；
- 以下命令**尚未实现**：`arche comment check`（没有入口能列出 `target` 已不在对象图里的
  孤儿评论，§11.2 与 §22.5 的「孤儿评论可报告」因此还缺一个入口）、`arche verify`。

### 17.8 暂存和源码

```bash
arche add <qname>...
arche add -A
arche add --file <path>
arche add --directory <dir>
arche unstage ...
arche reset
arche reset --hard
arche status [--porcelain] [--detail]
arche diff
arche diff --staged
arche commit -m <message> [--allow-empty]
arche source fetch/checkout/worktree/status/ls/cat/sync/changes/set-url
arche gc
arche repack
```

`arche verify` 与 `arche source log` **都不存在**（`Command` 枚举里没有 `Verify`，
`SourceCommand` 只有上面这些，且 `Cat` 只接受路径）；要看某个提交，用
`arche source checkout <commit>` 切过去再 `arche source cat <path>`。

## 18. v1 功能覆盖对照

| v1 功能 | v2 对应 |
|---|---|
| 设计对象创建/编辑/删除 | `arche create/update/rm`，类型名带空间前缀 |
| 依赖 | `explicit_dependencies` / `implicit_dependencies`，只存 qname |
| 内部类型 | 通过 `parent` 表达，不建 `Inner*` |
| 设计结构 System/Module/Layer | `TechnicalSystem/Module/Layer` + `ObjectList` |
| 独立文档树 | 删除；文档字段投影 |
| 文档 text/list/topic/block/mermaid/html | `DocumentText/List/Topic/Code/Mermaid/Html` |
| 文档评论 | 独立评论存储，按 target 挂接，不进入对象图 |
| 概念空间 | 三个目录 + 一个 `Concept` 类型 + 文字 relations |
| 需求锚点文档 | 需求对象树 |
| JSON / Markdown | 对象字段投影的 JSON / Markdown，用 `arche update --json` 写入 |
| 文档搜索 | `arche search --text` |
| 文档校验 | `arche check` |
| `batch` 计划 | `arche batch --json`，格式升级到 v2 |
| 评论 | `arche comment` |
| 暂存/add/reset/diff/status/commit | 保留 |
| `add --file/--directory` | 保留 |
| `status --porcelain` | 保留 |
| `source fetch/checkout/worktree/sync/changes` | 保留 |
| checkout/branch delete | 保留 |
| `show/log/ls/search` | 保留并扩展 |
| `gc/repack` | 保留，PAK2 |
| 本地/HTTP/SSH remote | 保留 |
| HTTP token / SSH key | 保留 |
| 宿主 sshd、强制命令、ACL | 保留 |
| PUSH1 bundle | 升级 PUSH2 |
| ref CAS、fast-forward、flock | 保留 |
| MR 文档差异、对象差异 | 保留，按字段/对象投影 |
| MR 懒加载、折叠 | 保留 |
| 设计空间树类型标记 | 保留并扩展 |
| 长文档按需加载 | 保留 |
| 设计写作技能 | 更新 v2 字段、前缀、概念 |
| enum/class 分类和模块分治规则 | 保留并更新 |

## 19. Foundry 集成和界面

### 19.1 设计空间页面

- 技术树：System/Module/Layer、File/Namespace、Class/Struct/Enum/Interface/Method/Function/Mixin/Part；
- 需求树：RequirementRoot/User/Story/System/Module/Function/Interaction；
- 概念树：`concept/domain`、`concept/requirement`、`concept/technical`；
- 每项显示类型徽标，不依赖语言标记推断类型；
- 长文档只加载字段/章节大纲，展开后按需获取内容；
- Topic 和字段可折叠；
- HTML 使用沙箱 iframe；Mermaid 使用内置渲染；
- 评论侧栏按 target 加载，不嵌入对象。

### 19.2 合并请求

- MR 保存源/目标分支、创建时 commit、合并结果；
- 审批状态从 Task 派生；
- 页面初始只加载 MR 摘要，不计算完整 diff；
- 展开 changes 时再请求 `/changes`；
- 差异按对象 qname 和字段分组；
- 文档差异按字段投影生成 Markdown 行 diff；
- 需求/技术/概念对象分别展示；
- 评论不进入设计 diff，评论活动独立展示；
- 支持快进合并和分支删除。

### 19.3 API

保留：

```text
GET  /api/v1/projects/{project}/merge-requests
POST /api/v1/projects/{project}/merge-requests
GET  /api/v1/projects/{project}/merge-requests/{id}
POST /api/v1/projects/{project}/merge-requests/{id}/merge
GET  /api/v1/projects/{project}/merge-requests/{id}/changes
POST /api/v1/projects/{project}/arche/branches/delete
```

新增或调整：

```text
GET  /api/v1/projects/{project}/arche/search
GET  /api/v1/projects/{project}/arche/elements/{hash}
GET  /api/v1/projects/{project}/arche/elements/{hash}/section
GET  /api/v1/projects/{project}/arche/requirements
GET  /api/v1/projects/{project}/arche/concepts
```

### 19.4 评审

- MR 详情使用 `review` 读取元数据、Task、状态，不计算 diff；
- changes 端点负责对象/字段/文档差异；
- MR 页面使用懒加载和折叠；
- 文档字段按需加载；
- 对象类型徽标和字段标签由 schema 生成。

## 20. 技能和智能体

### 20.1 design-writing

更新：

- 技术对象类型前缀 `Technical`；
- 文档对象前缀 `Document`；
- 字段目标类型表；
- 不再有 `field_list`；
- Enum 只包含常量变体；数据携带 enum 按 Class；
- Module 用于复杂度分治，拆出内聚子模块；
- 父类、接口、混入由结构字段投影；
- 使用 `DocumentText/List/Topic/Code/Mermaid/Html` 描述内容。

### 20.2 arche

更新：

- `arche search` 新过滤器和 JSON；
- 技术/需求/概念三个空间；
- 需求对象命令；
- 概念目录和链接；
- 独立评论；
- 文档字段路径。

### 20.3 需求和概念技能

- 需求分析技能改为写入需求对象；
- 概念写作技能区分 `concept/domain`、`concept/requirement`、`concept/technical`；
- 同名概念必须建立 link 并写清差异。

### 20.4 agent runtime

- design baseline 和 codesummary 使用 v2 类型；
- 枚举/类分类规则更新；
- 搜索使用 `arche search`，不逐对象调用 `arche show`；
- 设计写入技能和测试同步更新。

## 21. 实现阶段

1. **对象和存储内核**：DSO2/CMT2、对象仓库、符号、Root、refs、pack。
2. **技术对象和文档字段**：schema、字段校验、投影、CLI 基础。
3. **暂存和源码**：index/worktree、source、diff、commit。
4. **远程**：PUSH2、HTTP/SSH、host sshd、ACL。
5. **需求空间**：需求对象、交互、UI、层级校验。
6. **概念空间**：三个目录、Concept、文字 relations、引用检查。
7. **评论**：独立存储、target 索引、孤儿检查。
8. **搜索和校验**：search、check、lint、JSON/Markdown 投影。
9. **Foundry UI/MR**：树、懒加载、字段投影、changes、评论。
10. **技能和智能体**：设计写作、需求、概念、命令提示。
11. **v1 功能对等验收**：逐项核对第 18 节。
12. **替换 v1**：新仓库使用 v2；v1 停止写入。

## 22. 验收

### 22.1 对象模型

- 所有对象都有 qname、name、文件和类型；
- qname 由父对象/字段/列表项规则生成；
- 所有列表有顺序；
- `ObjectList` 和 `DocumentParagraphList` 是对象；
- 同一名称可在不同父对象、概念目录和空间中出现；
- 不存在 `Inner*` 对象类型；
- 不存在 `field_list`；
- 不存在 Table/Quote 文档对象；`DocumentImage` 是正式文档对象，只用于 `ui_mockups` 视觉稿（见 4.5）。

### 22.2 技术文档

- 每个字段目标类型符合 schema；
- 父类、接口、混入、依赖由结构字段投影；
- 文档变更不改变结构引用；
- 技术对象可完整渲染文档；
- MR 文档差异按字段生成。

### 22.3 需求

- 需求系统/模块/功能/交互是显式对象；
- 交互挂在功能下；
- 流程图是独立的 `InteractionFlow` 对象，正文是它的 `description` 文字；
- UI 图是交互元素 `ui_mockups` 上的 `DocumentImage`；
- 需求节点可完整文档化；
- 需求概念引用 `concept/requirement`。

### 22.4 概念

- 三个顶层目录存在；
- 同一名称可在三个目录出现；
- 概念有 qname；
- 不同概念用 `explanation` 的文字说明差异（概念没有 `relations` 字段）；
- `arche concept list` 能列出全部概念；概念引用由 `arche show` 解析 qname。
  （没有 `arche concept check`：`arche check` 只跑需求与交互两个空间。）

### 22.5 评论

- 评论修改不改变目标对象 hash；
- 评论可按 target 查询；
- 设计 diff 不包含评论；
- 孤儿评论可报告。

### 22.6 v1 对等

- 第 18 节全部通过；
- 远端、SSH、worktree、push、GC、repack、搜索、UI、MR、技能均有测试；
- 现有 Foundry 项目可创建 v2 设计空间；
- 智能体可用 v2 完成一轮技术设计、需求设计和概念维护。

## 23. 当前实现与剩余工作

本节记录截至 2026-11-23 的实际实现状态。它不改变前面的目标设计，只说明哪些已经落地、哪些仍缺。

**2026-11-24 补充**：

- 创作能力补齐：`create` 支持 `--file`、`--module`、`--source`；新增
  `structure assign/list/unassigned/check`、`arche check`、`comment clear`、
  `commit --author`、`source ls`、`source cat`。
- PUSH2 bundle、`incoming/` quarantine、fast-forward 检查和 ref CAS 已落地；
  `deploy/` 提供 SSH forced command 和 AuthorizedKeysCommand。
- Foundry 已切换：新项目创建为 Arche 仓库；v1 实现已删除；
  design_baseline、CodeSummary、技能和平台提示词改用 `arche` 命令和对象字段。
- 仍未实现：源码 AST 解析、Foundry 专属 Arche 页面、tag/更多 ref 操作、
  Arche client/server 的 HTTP/SSH 端到端与并发测试。

### 23.1 已实现

- `DSO2` 对象记录、`CMT2` 提交记录、SHA-256 内容寻址；
- `.arche/` 对象、符号、提交、快照和临时目录；
- worktree/index、`add`、`unstage`、`status`、`diff`、`commit`、`reset`；
- 分支列表、创建、删除和 `checkout`；
- `TechnicalSystem`、`TechnicalModule`、`TechnicalLayer`、`TechnicalDirectory`、`TechnicalFile`、`TechnicalNamespace`；
- `TechnicalClass`、`TechnicalStruct`、`TechnicalEnum`、`TechnicalInterface`、`TechnicalMethod`、`TechnicalFunction`、`TechnicalMixin`、`TechnicalPart`；
- `TechnicalVariable`、`TechnicalConstant`、`TechnicalMember`、`TechnicalProperty`、`TechnicalEnumValue`、`TechnicalArgument`、`TechnicalReturnValue`；
- `DocumentText`、`DocumentList`、`DocumentParagraphList`、`DocumentTopic`、`DocumentMermaid`、`DocumentHtml`；
- 技术、需求和概念的文档字段写入与类型校验；
- 需求用户、故事、系统、模块、功能对象；
- 独立评论存储、按 target 查询、解决、clear/restore；`arche comment check` 仍未实现
  （见 §17.7），孤儿评论目前没有入口可列出；
- 三个概念目录、同名概念；
- `search`、`check`、`show --format text|json|md`；
- `source fetch`、`source checkout`、`source worktree`、`source status`、`source sync`（按 tracked file 建 File 对象）；
- `add --file`（当前只级联 File、files 列表和 technical root）；
- 本地路径远程、HTTP 远程、SSH stdio 远程；
- `arche_server` HTTP 和 `--stdio`；
- HTTP Bearer token 客户端读取和服务端校验。

### 23.2 剩余工作

#### A. 完整源码对象模型与同步

对象模型（Layer、Directory、File、Namespace、Class、Struct、Enum、Interface、Method、Function、Mixin、Part）已经存在。

Arche 内部**不提供源码 AST 解析**：

- `source sync` 只建立 `TechnicalDirectory` 和 `TechnicalFile`；
- Namespace、Class、Struct、Enum、Interface、Method、Function、Mixin、Part 由技能/智能体通过 CLI 创建和维护；
- 继承、接口、混入、`on`、`overrides`、依赖关系也由调用方写入。

还需要：

- `source sync` 删除、重命名和移动 File/Directory 时的 qname 迁移；
- `add --file` 按 File 关联、source 路径和 parent 链级联暂存相关对象，而不是只暂存 File 和 file 列表；
- `add --file` 同时暂存这些对象的文档字段对象；
- `arche check` 校验继承、接口、混入、override 和依赖。

验收：

- 一个真实源码仓库 sync 后得到 Directory/File 树；
- 智能体创建的 Namespace/Class/Method 能通过 `add --file` 按文件正确暂存；
- 重命名文件时 File 对象和目录链正确迁移；
- `arche check` 能校验继承、接口、混入、override 和依赖。

#### B. 远程协议硬化

`PUSH2` 已经落地（见 §14.3）：bundle 上传、`incoming/` quarantine、hash/路径/闭包/符号校验、
ref `expected-old` CAS、非 force 的 fast-forward 检查、`flock` 保护的 ref 临界区、多 ref 更新、
受保护分支与 admin token、`gc`/`repack` 与 pack 传输都已实现，HTTP 与 stdio 两条传输都走同一份
`arche_server::Push::commit`。

还需要：

- pack 传输的增量优化（当前一次 push 的代价是它带的差量，但接收端仍按名字逐条读记录）。

验收：

- 并发 push 不丢失 ref；
- 失败 push 不改变任何可见分支；
- 非 fast-forward push 被拒绝；
- 未引用但已上传记录可被 GC；
- pack 能完整同步对象、符号和提交。

#### C. SSH 部署

`deploy/` 已提供宿主 sshd 配置（`sshd_config.example`）、安装脚本（`install.sh`、
`install-sshd.sh`）、`foundry-arche` 服务账户、`AuthorizedKeysCommand`（`foundry-arche-authorized-keys`）、
forced command（`foundry-arche-stdio`）、allowlist 与 admin key 区分，见 §14.4。

还需要：

- 仓库 ACL（当前是 allowlist 级别，不是按仓库的角色授权）；
- 工作区 `.arche/config` 凭证 URL 刷新。

验收：

- 新胶囊只能访问允许的仓库；
- 不支持的命令被拒绝；
- push/fetch 使用宿主 sshd 和服务账户完成；
- 工作区不会保留旧 remote URL。

#### D. 文档和 CLI 完整性

已实现：`arche update --json` 写入全部文档字段、`batch` envelope、`arche search --text`、
`show --format json` 输出完整对象字段和文档内容、`unstage --file`、`reset <qname>`、
`add --directory`、`gc`、`repack`、`clone --branch`。

还需要：

- `arche log` 展示提交快照；
- `arche check` 的完整 schema 校验（当前只校验需求与交互两个空间）；
- `arche check interaction` 的 qname 段结构校验：现在只校验父对象类型与引用种类，`create` 之外的
  形状（`panel` 不在 `page` 下、`command` 子命令不是父命令的直接子段、顶层元素不是 `command`/`mode`）
  没有诊断；从对端 push 进来的对象集因此可以带着与层级不符的 qname 通过检查；
- tag 和更多 ref 操作；
- 概念空间的写入口：`concept set/show/ls/mv/rm`、`feature`/`relation`/`alias`、`concept check`；
- `arche create` 对七类技术子对象（Variable/Constant/Member/Property/EnumValue/Argument/
  ReturnValue）的创建入口。

验收：

- v1 文档导入/导出工作流可以在 Arche 中完成；
- 单对象和整棵文档树的 JSON 往返幂等；
- `check` 能定位字段类型、qname 和引用错误。

#### E. 技能和智能体

还需要：

- `arche` 技能切换到 `arche` 命令；
- `design-writing` 技能切换到 Arche 对象和字段；
- 需求分析、交互设计、UI 设计技能切换到需求对象；
- 概念维护技能切换到三个概念目录和文字 relations；
- agent runtime 的 design baseline、codesummary 和测试同步更新；
- 技能中不再使用 `ds`、`documents/`、`field_list` 等 v1 概念。

验收：

- 智能体只读技能就能完成一套 Arche 技术/需求/概念设计；
- 技能中的命令、qname、字段名和实际 CLI 一致；
- 技能测试覆盖 `arche search`、需求交互和评论。

#### F. 测试和验收

还需要：

- HTTP/SSH 端到端测试；
- token 认证测试；
- 分支和远程分支测试；
- source sync 的真实 Git 仓库测试；
- 完整 v1 功能对照测试；
- 并发 push / ref CAS 测试；
- pack / GC / repack 测试；
- 大型文档投影和搜索性能测试。

### 23.3 明确不在本轮范围

- Foundry 设计空间页面；
- 合并请求页面、MR 变更接口和 MR 懒加载；
- Foundry UI 中的对象类型徽标、折叠和按需加载；
- Task/MR 审批流程接入。

### 23.4 建议顺序

1. 完整源码对象模型；
2. `source sync` 和 `add --file` 级联；
3. SSH 部署的仓库 ACL 与凭证刷新；
4. 概念空间与七类技术子对象的写入口；
5. 文档 CLI 和 JSON/Markdown 完整输出；
6. v1 功能对照和端到端测试；
7. 最后接 Foundry UI/MR。
