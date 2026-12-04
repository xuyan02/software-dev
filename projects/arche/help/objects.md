对象共同规则：

  qname    全局唯一，格式 <parent>/<name>
  name     本地 key，不能含空格、/、.
  parent   父对象 qname；Root 没有 parent

方法 qname：

  <parent>/<prototype>

方法没有独立的 name：`arche create technical-method --prototype "<name>(<types>) -> <return>"`
的规范化原型文本就是本地 key，例如 `technical/ns/task/add(int,int)`。hash8 或 `#`
分隔的写法不存在，用 `#` 拼出的 qname 任何命令都找不到。原型文本不保存为字段，
`arche update --prototype` 会被拒绝。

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
    interaction/system/<system>/page/<page>/dialog/<name>         InteractionDialog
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
