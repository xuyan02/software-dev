对象共同规则：

  qname    全局唯一。技术、需求、概念对象的格式是 <parent>/<name>；交互对象的 qname
           不能由 parent + name 推导——创建命令会在 parent 与 name 之间插入类型段
           （page/panel/menu/dialog/tooltip/element 等），见下文交互目录
  name     本地 key，不能含空格、/、.（技术方法的本地 key 是例外：见下）
  parent   父对象 qname；Root 没有 parent

方法 qname：

  <parent>/<prototype>

方法没有独立的 name：`arche create technical-method --prototype "<prototype>"` 的
**原型原文**就是本地 key，没有任何规范化步骤——空格、括号、`->` 全部保留。因此
`arche create technical-method --parent technical/ns/task --prototype "add(int, int) -> int"`
建出的 qname 是 `technical/ns/task/add(int, int) -> int`，包含空格；按
`technical/ns/task/add(int,int)`（挤掉空格）去 `arche show`、`arche update`、`arche comment
add` 都找不到对象。要让 qname 好拼，就把原型写成不带多余空格的单段文本（例如
`add(int,int)`），它保存成什么样，qname 就是什么样。hash8 或 `#` 分隔的写法不存在，用 `#`
拼出的 qname 任何命令都找不到。原型文本不保存为字段，`arche update --prototype` 会被拒绝。

技术对象：

  technical                        TechnicalRoot
  technical/<system>               TechnicalSystem
  technical/<system>/<module>      TechnicalModule
  technical/<system>/<layer>       TechnicalLayer
  technical/directory/<path>       TechnicalDirectory
  technical/file/<path>            TechnicalFile
  technical/namespace/<name>       TechnicalNamespace
  <namespace>/<name>               TechnicalClass / TechnicalStruct / TechnicalEnum /
                                   TechnicalInterface / TechnicalMixin / TechnicalFunction
  <owner>/<name>                   TechnicalVariable / TechnicalConstant / TechnicalMember /
                                   TechnicalProperty / TechnicalEnumValue /
                                   TechnicalArgument / TechnicalReturnValue
                                   这些类型目前没有 `arche create` 入口，只能被读取；
                                   它们的 qname 规则用于识别已有记录。
  <type>/<prototype>               TechnicalMethod
  <class>/<random>                 TechnicalPart

项目对象：

  project                                 ProjectRoot
  project/document                        ProjectDocument
    document                              DocumentParagraphList

需求对象：

  requirement
    requirement/user/<role-id>             RequirementUser（假想角色）
    requirement/story/<name>               RequirementStory
    requirement/system/<name>              RequirementSystem
    <system>/<name>                        RequirementModule
    <module>/<name>                        RequirementFunction

概念对象：

  concept
    concept/domain
    concept/requirement
    concept/technical
    concept/<dir>/<key>                    Concept
    concept/<dir>/<subdir>                 ConceptDirectory

共享/文档对象：

  interaction                            InteractionRoot
    interaction/system/<root>            InteractionSystemRoot
    interaction/system/<system>          InteractionSystem
      interaction/system/<system>/page/<name>        InteractionPage
      interaction/system/<system>/dialog/<name>      InteractionDialog
      interaction/system/<system>/command/<name>     InteractionCommand
      interaction/system/<system>/mode/<name>        InteractionMode
    # 嵌套容器接在宿主后面，宿主必须是 page / panel / dialog；下面以 page 为例：
    interaction/system/<system>/page/<page>/panel/<name>          InteractionPanel
    interaction/system/<system>/page/<page>/menu/<name>           InteractionMenu
    interaction/system/<system>/page/<page>/notification/<name>   InteractionNotification
    interaction/system/<system>/page/<page>/tooltip/<name>        InteractionTooltip
    # 交互元素下的子元素，宿主可以是 page/panel/dialog/menu/notification/tooltip：
    interaction/system/<system>/page/<page>/element/<name>        InteractionElement
    interaction/flow                     InteractionFlowRoot
    interaction/flow/<dir>               InteractionFlowDirectory
    interaction/flow/<name>              InteractionFlow

  root
  <owner>/<field>                       仅文档正文字段（DocumentText /
                                        DocumentParagraphList / DocumentMermaid）
  <owner>/<random>                      DocumentImage（ui_mockups 内嵌）
  <list>/<random>                       DocumentTopic（文档正文中的 topic）
  <topic>/body                          DocumentParagraphList
  <owner>/<random>                      DocumentCode / DocumentHtml（文档正文块）

交互对象的位置规则（宿主、medium 约束、Flow 引用）见 `arche help interaction`，
各类型的字段见 `arche help interaction-<kind>`。
