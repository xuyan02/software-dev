字段类型：

  SymbolHash        名称/qname 引用；访问器返回 StringRef
  ObjectHash        对象引用；访问器返回 ObjectRef
  Vec<SymbolHash>   名称/qname 列表；StringRefList
  Vec<ObjectHash>   对象列表；ObjectRefList
  String            普通文本
  bool              布尔标记
  u8                小整数
  SourcePath        文件路径
  SourceSpan        文件路径 + start + end
  GitCommit         源码 Git commit

文档字段存储类型：

  position, app_form                          DocumentText
  responsibilities, features, needs, ...      内联字符串列表（JSON 字符串数组）
  usage, design_points, ui_mockups, ...       内联 topic 列表
  explanation                                 内联段落列表（JSON 字符串数组）
  narrative, document                         DocumentParagraphList

没有任何对象带 `flow` 文档字段：流程图是独立的 `InteractionFlow` 对象
（`interaction/flow/<name>`），内容是它的 `description` 字符串，不是
`DocumentMermaid`，也不能用 `--json '{"flow": ...}'` 写。

内联 topic 列表的 JSON 形状：

  [{"type": "topic", "title": "标题", "body": ["第一段", "第二段"]}]

`type` 不能省略：没有 `type` 的对象块会按文档块的规则解析，要求有
`text`/`content`，否则以 "document block has no text" 失败。

视觉稿 topic 也可以带一张图片：

  [{"type": "topic", "title": "默认", "body": [], "image": "interaction/.../image/..."}]

注意：`prototype` 和 `returns` 不是任何对象的文档字段。方法原型只是
`arche create technical-method --prototype` 的输入（原型文本构成方法的 name 与
qname，文本本身不保存），返回值是 `return_value` 指向的 TechnicalReturnValue 对象。

DocumentParagraphList 仍用于文档正文，其元素可以是：

  DocumentText
  DocumentList
  DocumentTopic
  DocumentCode
  DocumentMermaid
  DocumentHtml

常用技术对象字段：

ProjectRoot
  document      ProjectDocument

ProjectDocument
  document      DocumentParagraphList（定位、背景、目标、非目标、分期计划、约束、风险）

TechnicalRoot
  file          ObjectList<TechnicalFile>
  directory     ObjectList<TechnicalDirectory>
  namespace     ObjectList<TechnicalNamespace>
  system        ObjectList<TechnicalSystem>

TechnicalSystem
  members, modules, layers, constants, variables
  position, responsibilities, non_responsibilities, features, non_features,
  invariants, constraints, design_principles, external_dependencies,
  usage, design_points

TechnicalModule
  members, dependencies, constants, variables
  position, responsibilities, non_responsibilities, features, non_features,
  invariants, constraints, design_principles, usage, design_points

TechnicalLayer
  members, dependencies, position

TechnicalDirectory
  source: SourcePath, children, position

TechnicalFile
  source: SourcePath, entities, position

TechnicalNamespace
  children, entities, constants, variables, position

TechnicalClass
  namespace, file, module, source, superclass, interfaces, mixins,
  explicit_dependencies, implicit_dependencies, method, types, parts,
  constants, members, properties, position, responsibilities,
  non_responsibilities, features, non_features, invariants, constraints,
  design_principles, usage, design_points

TechnicalStruct
  namespace, file, module, source, dependencies, method, types, constants,
  members, position, invariants

TechnicalEnum
  namespace, file, module, source, dependencies, values, position

TechnicalInterface
  namespace, file, module, source, extends, dependencies, methods, position,
  responsibilities, non_responsibilities, features, non_features, invariants,
  usage, design_points

TechnicalMethod
  source, is_static, is_async, is_abstract, is_const, overrides,
  explicit_dependencies, implicit_dependencies, position, arguments,
  return_value, usage, design_points

TechnicalFunction
  namespace, file, module, source, is_async, explicit_dependencies,
  implicit_dependencies, position, arguments, return_value, usage, design_points

TechnicalMixin
  namespace, file, module, source, on, superclass, interfaces, mixins,
  explicit_dependencies, implicit_dependencies, methods, types, position,
  responsibilities, non_responsibilities, features, non_features, invariants,
  usage, design_points

TechnicalPart
  source, explicit_dependencies, implicit_dependencies, members, methods, types

TechnicalVariable
  source, ty, position

TechnicalConstant
  source, ty, position

TechnicalMember
  source, ty, is_static, is_const, position

TechnicalProperty
  ty, getter, setter, position

TechnicalEnumValue
  source, position

TechnicalArgument
  source, ty, position

TechnicalReturnValue
  source, ty, position

`--json` 输入契约（各对象页共用这一份，页面只列自己的字段）：

  `create`/`update` 的 --json 可以传文件路径、`-`（stdin）或直接传 JSON 对象；
  JSON 最后应用，优先于同一命令上的普通参数；
  JSON 支持当前对象的全部字段；
  复杂文档字段用 "fields": {"<field>": ...} 传入，形状与 `arche show --format json`
  一致，能写什么由上面的“文档字段存储类型”一节决定。

批量写入用 batch 信封（`arche batch --json <file>`；这个入口只接受文件路径，
不支持 `-`（stdin）或内联 JSON），键是 "objects"，每个条目自带 kind/name/parent：

  {
    "objects": [
      {"kind": "requirement-function", "name": "create-order",
       "parent": "requirement/system/...", "display_name": "创建订单"}
    ]
  }

它同样按“JSON 最后应用”的规则写到每个对象上。
