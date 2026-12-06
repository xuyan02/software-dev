交互空间

定义：

  交互设计文档把需求功能落成用户可感知的界面或命令行描述。文档写清用户看到
  什么、能操作什么、操作后看到什么，以及失败和分支如何呈现。它不是运行时契约，
  不是代码，也不是界面像素稿。

  交互设计只写设计，不写实现：

  - 不执行行为；
  - 不解析表达式；
  - 不生成界面代码；
  - 不写 HTML、CSS、接口、数据库字段或状态机。

  这些属于实现阶段，不写进交互设计。

  交互设计不重新定义需求。功能是否存在、功能的前置条件、输入、输出和效果，都由
  需求空间决定；交互空间只回答这些功能通过什么界面或命令行呈现，以及用户怎样
  使用它们。

与需求空间的关系：

  requirement
    user / story / system / module / function
  interaction
    system / 交互对象 / flow

  - 依赖方向是 interaction -> requirement，需求空间不反向引用交互空间。
  - 一个 RequirementSystem 恰好对应一个 InteractionSystem。
  - 只给有用户可见交互的 RequirementFunction 建 Flow。
  - 没有用户可见交互的功能不建 Flow；它的行为由 RequirementFunction 的 effects
    描述。
  - 需求故事只写到功能层；页面、按钮、字段、命令等细节写在交互空间。

结构：

  interaction
    system                         InteractionSystemRoot
      <InteractionSystem>
        page | dialog | command | mode        顶层交互对象
        panel | menu | notification | tooltip 容器和浮层
        button | text-input | table | ...     基础对象
    flow                           InteractionFlowRoot
      InteractionFlowDirectory
      InteractionFlow

  说明：

  - `interaction/system` 下只放系统；`interaction/flow` 下只放 Flow 和 Flow 目录。
  - System 不拥有 Flow；Flow 通过 function 字段指向需求功能。
  - page、dialog、根 command、mode 是顶层对象，进入 InteractionSystem.top_level。
  - panel、menu、notification、tooltip 和基础对象挂在宿主对象下。

对象：

  InteractionRoot          交互空间根
  InteractionSystemRoot    系统骨架
  InteractionFlowRoot      流程骨架
  InteractionSystem        一个需求系统对应的交互系统
  具体交互对象              page、dialog、command、mode、panel、menu、notification、
                            tooltip 与 29 种基础对象，共 37 种类型
                            （记录类型都是 InteractionElement，由 kind 区分具体种类；
                            `arche help objects` 里 `element/<name>` 那一行指其中挂在
                            `element/` 段下的基础对象）
  InteractionFlow          一个功能的交互流程
  InteractionFlowDirectory 组织 Flow 的目录

下级帮助（写对象前先查对应帮助）：

  arche help interaction-system    交互系统：对应需求系统、medium、top_level、entry
  arche help interaction-flow      交互流程：功能、元素、文字描述、Flow 目录

  容器和浮层：

    arche help interaction-page
    arche help interaction-panel
    arche help interaction-dialog
    arche help interaction-menu
    arche help interaction-notification
    arche help interaction-tooltip

  基础对象：

    arche help interaction-button
    arche help interaction-link
    arche help interaction-text
    arche help interaction-image
    arche help interaction-badge
    arche help interaction-avatar
    arche help interaction-progress
    arche help interaction-chart
    arche help interaction-divider
    arche help interaction-text-input
    arche help interaction-number-input
    arche help interaction-password-input
    arche help interaction-textarea
    arche help interaction-select
    arche help interaction-combobox
    arche help interaction-checkbox
    arche help interaction-radio-group
    arche help interaction-switch
    arche help interaction-date-picker
    arche help interaction-date-range-picker
    arche help interaction-time-picker
    arche help interaction-slider
    arche help interaction-file-upload
    arche help interaction-rich-text-editor
    arche help interaction-code-editor
    arche help interaction-table
    arche help interaction-list
    arche help interaction-tree
    arche help interaction-pagination

  CLI 对象：

    arche help interaction-command
    arche help interaction-mode

交互对象定位：

  交互对象是用户可感知的一个界面或命令行单位。它是交互设计文档中的模板或描述，
  不是运行时控件，不是 DOM 节点，也不是代码组件。

  一个交互对象描述“这一种页面/按钮/输入框/命令”，不是某一次运行时的数据。因此
  不写实际 URL、实际选项值、实际表格数据、实际日期范围或实际用户输入。

  每种交互对象有独立的对象类型和独立的字段集合。类型由创建命令决定，创建后不能
  改变；需要另一种类型时创建新对象。

公共字段：

  --name          qname 的本地 key，小写 kebab-case；必填
  --parent        宿主对象 qname；除 `init` 建出的 InteractionRoot、
                  InteractionSystemRoot、InteractionFlowRoot 外，创建时必须给出
                  （`arche create interaction-system` 固定在 `interaction/system` 下，
                  不用 `--parent`）。page、dialog、panel、menu、notification、
                  tooltip、command 的宿主种类由创建与检查强制；基础对象（button、
                  list、pagination 等）的宿主种类是设计约定，创建时只拦一层：宿主
                  只能是 page、panel、dialog、menu、notification、tooltip 或 command
  --position      一句话说明对象在界面上的作用；所有交互对象必填，`arche check interaction` 要求非空
  --note          特殊状态、替代文本、回退、边界说明；可重复，整体替换
  --display-name  控件名称；除 Flow、System 等结构对象外的所有交互对象必填

公共写法：

  - `--name` 只写本地 key，例如 `save`、`task-list`、`issue`；不写完整 qname。
  - `--position` 用一句话说明用户在这个对象上做什么或看到什么；不写实现方式。
  - `--note` 每条写一个明确事实；可以写替代文本、空状态、禁用原因、回退显示；
    不写可执行条件或表达式。
  - 子元素的顺序就是界面上的顺序；创建子对象时自动维护，不手工写 hash。
  - 类型专属字段只写该类型允许的字段；不属于该类型的字段会报错。
  - 可省略的类型字段省略即「未记录」：记录里是 `null`，不是某个默认值。需要表达
    「明确为 false / none / 0」时必须写出来，默认值不会写进记录，消费者不能把
    `null` 当成 false/none/0。
  - 例外只有两处，它们没有 `null` 态，省略时写入的是确定的值：`dialog` 的 `modal`
    省略写 `true`（要非模态必须写 `--modal false`）；`slider` 的 `min`、`max` 省略
    写 `0`（要别的值必须显式写出来）。
  - 交互对象不写下列禁用字段：source、alt、style、color、size、icon、action、
    target、operation、visible_when、enabled_when、busy_when。下文与类型页提到
    「禁用字段」都指这一份清单。
  - 图片的替代文本写在 `--note`；运行时数据、实际选项值、实际表格数据、实际
    日期范围不写。
  - 任何自由文本字段（`--label`、`--placeholder`、`--validation`、`--note`、`--text`、
    `--value-description` 等）都不写口令、密钥、令牌或真实凭据；输入框的 `--default`
    同样不写真实值。设计记录会进入提交历史与共享远端，`arche check interaction`
    不校验取值。

检查范围：

  `arche check interaction` 只校验结构与必填，不校验字段取值。这一份是全套帮助里
  唯一的检查范围汇总；类型页只写本类型的宿主与字段，不再各写一份。

  - 校验：每种交互元素的必填字段（`display_name`、`position` 非空，加上该类型自己的
    必填项，例如 `label`、`text`、`options_description`、`columns`、`prompt_text`）；
    tooltip 的 `anchor` 存在且属于同一交互系统；menu、notification、tooltip 的宿主
    必须是 page、panel 或 dialog；children 去重，不能出现 command、mode、page、
    dialog、menu、notification、tooltip，panel 只能挂在 page、panel、dialog 下，
    非容器不能有 children；system 与 RequirementSystem 一一对应且 `name` 相同；
    `medium` 只能是 ui 或 cli；`top_level` 成员类型与 `medium` 一致；`entry` 存在且
    属于当前系统；Flow 的 `name` 等于 function 的本地名、`function` 是
    RequirementFunction 且每个功能最多一个 Flow、`elements` 非空且至少包含一个
    非容器基础元素并都属于同一交互系统、`description` 非空；Flow 目录不成环。
  - 不校验：类型字段的取值（数值区间倒置、`--step 0`、默认值落在区间外、口令样式的
    文本）；`display_name` 的写法（是否带控件类型后缀）；`top_level` 是否真的收全了
    所有 page 和 dialog（只校验成员类型）；每个有用户可见交互的功能是否都有 Flow
    （只校验重复方向）；command 的 `parameters`；mode 的 `commands` 与已删除命令的
    一致性；同一容器内元素的层级是否合理；children 是否成环。

  取值规则由 `arche help interaction-<kind>` 的「字段」「写法」给出，写的时候自己保证。

本页放交互空间共用的设计方法、公共字段、公共写法与检查范围；具体类型字段和命令见下级帮助。

设计要求：

  1. 交互设计必须落到用户可感知的对象上。
     用户看不到的状态、内部任务、数据库记录、日志、接口调用不是交互对象。
     用户能看到的页面、对话框、提示、命令、提问才是交互对象。

  2. 每个元素和每个 Flow 都必须能直接指导实现。
     元素要写清：它是什么、出现在哪里、显示什么、用户怎样操作、什么情况下不可用。
     Flow 要写清：用户从什么状态开始、经过哪些界面和元素、得到什么结果、失败时
     怎么办。

  3. 交互对象是设计文档中的模板，不是运行时实例。
     同一个元素描述的是“这一种按钮/输入框/列表”，不是某一次运行时的数据。
     因此不写实际 URL、实际选项值、实际表格数据、实际日期范围。

  4. 行为只写在 InteractionFlow。
     元素自己的 position 和 notes 只写静态作用、特殊状态和边界说明；操作、目标、
     可见条件、结果和分支写在 Flow。

  5. 文案、结构、行为分离。
     文案放在 text、label、content、placeholder 等字段；结构放在 kind、children
     和容器选择中；行为放在 Flow。不要用 notes 代替结构，也不要用 Flow 代替
     界面说明。

  6. 不写实现语义。
     不写 HTML、CSS、颜色、尺寸、图标、接口名、数据库字段、查询语句、表达式、
     脚本或条件 DSL。实现方式由实现阶段决定。

  7. 不为纯后台功能建 Flow。
     只有用户能看见或操作的功能进入交互设计。定时归档、后台同步、内部重算等
     没有用户可见交互的功能不建 Flow。

  8. 每个对象都要能通过结构校验。
     创建后运行 `arche check interaction`；有错误就修，直到没有输出。

设计顺序：

  1. 读需求空间。
     `arche show requirement --format md --recursive --with-qname`
     逐个功能判断：用户是否能看到或操作它？看不到的功能不进入交互设计。

  2. 建 InteractionSystem。
     一个 RequirementSystem 对应一个 InteractionSystem。
     `medium` 选 `ui` 或 `cli`；同一产品同时有 UI 和 CLI 时，需求空间应已经拆成
     两个 RequirementSystem。

  3. 确定入口。
     `entry` 只有一个，指向用户启动系统时进入的那个交互对象。它不必是顶层对象，
     但必须是当前系统中的用户可感知交互对象。

  4. 建顶层界面。
     UI 系统建 page 和 dialog；CLI 系统建根 command 和 mode。
     所有 page 和 dialog 都要进入 `top_level`；CLI 的根 command、mode 也进入
     `top_level`。

  5. 建容器和元素。
     用 page、dialog、panel 组织内容；用 menu、notification、tooltip 表达浮层；
     用基础元素表达按钮、输入、展示、数据表格等。元素只能放在容器中。

  6. 写 Flow。
     每个有用户可见交互的功能写一个 Flow。Flow 的名称等于功能本地名；Flow 的
     elements 列出用户实际操作的页面、容器和基本元素；description 用文字写清
     触发、步骤、结果和分支。

  7. 运行检查。
     `arche check interaction`。检查结构、引用、名称、必填字段、Flow 覆盖和
     基本元素；不执行行为，不解析表达式。

  8. 修复并重跑。
     按诊断逐条修复；修完后重新运行检查，直到没有输出。

自检规则：

  每轮设计完成后逐条检查；不通过就修复，然后重新运行受影响的规则。

  1. 每个 RequirementSystem 恰好一个 InteractionSystem，且 requirement_system 与
     name 对应同一个系统。
  2. medium 只有 ui 或 cli；UI 顶层只有 page、dialog，CLI 顶层只有根 command、
     mode。
  3. top_level 包含全部 page 和 dialog；panel、menu、notification、tooltip、
     基础元素不进入 top_level。
  4. entry 只有一个，指向当前系统中的用户可感知交互对象，不指向结构对象。
  5. 每个功能至多一个 Flow；同一功能有多个 Flow 会被 `arche check interaction` 报出。
     有用户可见交互的功能应当有 Flow，漏建由设计者自己保证（检查器不反向枚举功能）。
  6. Flow 的 name 等于功能本地名；Flow 的 qname 最后一段等于 name。
  7. Flow 的 elements 至少包含一个非容器基础元素；不能只列页面或对话框。
  8. Flow 的 elements 必须包含用户实际操作的按钮、输入框、表格、命令等；容器
     可以列，但不能代替具体元素。
  9. 每个 menu、notification 都有 page、panel 或 dialog 宿主；没有系统级独立
     通知。
  10. Tooltip 有 anchor，anchor 是同一系统中的交互对象。
  11. Dialog 有 modal；所有交互元素都有非空 display_name 和 position；Flow 和 System 没有 display_name。
  12. 非容器元素没有 children；元素不写「公共写法」里列出的禁用字段（source、alt、
      style、color、size、icon、action、target、operation、visible_when、
      enabled_when、busy_when）。
  13. 所有引用存在，所有对象属于当前系统，没有孤立元素或重复 Flow。
  14. 运行 `arche check interaction`，直到没有输出。

交互粒度：

  页面 Page
    用户在同一个任务上下文里持续停留的界面。一个页面围绕一个用户任务或一个
    稳定的工作上下文，不按数据库表、代码模块或接口划分。

  对话框 Dialog
    需要用户集中注意力的短任务或确认。可以模态，也可以非模态。它不是页面的
    内容区，也不是页面的一部分。

  面板 Panel
    页面或对话框内带标题的容器组。用于把相关内容分组；可以嵌套。它不是独立
    页面，也不是新的任务上下文。

  菜单 Menu
    从某个页面、面板或对话框上浮出的操作列表。菜单必须说明宿主界面；触发菜单
    的元素和操作写在 Flow。

  通知 Notification
    系统向用户展示的短消息。通知必须挂在页面、面板或对话框上，不能作为系统级
    独立对象。通知的标题和正文用 text 子元素表达。

  提示层 Tooltip
    解释某个元素或某个状态的短提示。必须用 anchor 指向被解释的交互对象；
    触发方式和显示时机写在 `--note` 或 Flow。

  命令 Command
    CLI 的一次性命令。根命令进入系统顶层；子命令挂在父命令下，完整调用由父链
    推导。命令可以同时有参数和子命令。

  模式 Mode
    CLI 的持续交互会话。进入后显示固定提示，接受命令或自由输入，直到退出。
    一次性的多步向导用 command + Flow 描述，不建 mode。

  基础对象
    按钮、链接、文本、图片、输入框、选择器、表格、列表、树、分页等。每种类型
    有独立的帮助，例如 `arche help interaction-button`、`arche help interaction-table`。

命名：

  - `name` 是 qname 的本地 key，使用小写 kebab-case，例如 `task-list`、
    `create-task`、`start`。
  - `display_name` 是交互控件的名称，不是控件文案，也不是业务功能名；所有交互
    对象都必须填（Flow、System 等结构对象除外）。
  - 子命令的 `name` 只写本级命令词，例如 `issue`、`list`；完整调用由父链推导，
    描述文字写完整调用，例如 `issue list`。
  - 同一父对象下 name 不能重复；不同父对象下可以同名。

display_name 怎么写：

  - 必须写成控件名称，格式是“业务限定 + 控件类型”，例如“任务列表页面”
    “启动按钮”“任务名称输入框”“保存成功通知”。
  - 控件类型必须作为名称的后缀出现。常用类型名：
      页面、面板、对话框、按钮、链接、文本、图片、头像、徽标、进度条、图表、
      分隔线、输入框、多行输入框、下拉框、组合框、复选框、单选组、开关、
      选择器、滑块、上传框、编辑器、表格、列表、树、分页器、菜单、通知、
      提示气泡、命令、模式
  - 不能只写业务功能名。按钮写“保存草稿按钮”，不能写“保存草稿”；输入框写
    “任务名称输入框”，不能写“任务名称”；页面写“任务列表页面”，不能写“任务列表”。
  - `display_name` 和 `--text` / `--label` 是两回事：`--text` 是按钮上显示的文字，
    `--label` 是输入框旁的标签，`display_name` 是控件对象本身的名字。控件名称
    说明“这是什么控件”，文案说明“控件上写什么”。
  - 同一页面有多个同类控件时，用业务限定区分：“保存草稿按钮”“保存并发布按钮”，
    而不是都叫“保存按钮”。
  - 没有可见文字的控件也要带控件类型，例如“表单与操作区分隔线”“任务分页器”
    “发布次数折线图”。
  - 命令和模式用“业务名 + 命令/模式”，例如“问题命令”“问题列表命令”“Shell 模式”。
  - 名称要简短、可直接辨认；不写句号或引号，不把状态写进名称
    （如“保存（加载中）”）；状态写 `--note`。

UI 效果图：

  每个 UI 交互对象都有 `ui-mockups` 字段。字段是内联 topic 列表，每一项的标题
  写元素和状态，图片以对象引用的形式挂在 topic 上。

  JSON 形状：

    [{"title": "默认", "body": [], "image": "interaction/.../image/..."}]

  上传 PNG：

    arche upload <element-qname> --field ui-mockups --title "<状态标题>" --file <png>

  上传会新增一个 topic 和一张 DocumentImage，并打印字段 qname 和 image qname。
  不带 `--title` 时 topic 标题写作“图像”。

  下载图片：

    arche download <image-qname> --file <png>

  DocumentImage 只保存 image/png 数据；设计阶段不写 URL。

  UI 设计阶段要求每个 UI 交互对象至少有一张效果图：

    arche check interaction --require-ui-mockups

创建、更新和检查：

  arche create interaction-system --name <name> \
    --requirement-system requirement/system/<name> --medium ui|cli
  arche create interaction-flow-directory --parent interaction/flow --name <name>
  arche create interaction-flow --parent interaction/flow \
    --function requirement/.../<function> --description <文字>

  每种交互对象使用自己的创建命令；字段就是该命令的参数：

  arche create interaction-page --parent interaction/system/<name> \
    --name <name> --display-name <页面控件名称> --position <一句话作用>
  arche create interaction-button --parent <宿主> --name <name> \
    --display-name <控件名称> --position <一句话作用> --text <按钮文字>
  arche create interaction-text-input --parent <宿主> --name <name> \
    --display-name <控件名称> --position <一句话作用> \
    --label <标签> --required true

  完整列表和每种类型的字段见：

    arche help interaction-system
    arche help interaction-page
    arche help interaction-button
    arche help interaction-text-input
    ...

  arche update <qname> --position <文字> --note <说明> --entry <qname>
  arche update <flow> --element <qname> --element <qname>
  arche update <button> --text <按钮文字>
  arche update <text-input> --label <标签> --required true

  arche check interaction

  更新参数与创建参数相同；不属于该类型的字段会报错。

批量修改多个对象用 `arche batch --json <file>`：plan 顶层是数组，每个元素一个操作。
未写出的字段保持不变。例如批量补 `display_name`：

  [
    {"op":"update","qname":"interaction/system/platform/page/sign-in",
     "display_name":"登录页面"},
    {"op":"update","qname":"interaction/system/platform/page/task-detail/panel/task-summary/element/claim",
     "display_name":"领取任务按钮"},
    {"op":"create","kind":"interaction-button",
     "parent":"interaction/system/platform/page/task-detail/panel/task-summary",
     "name":"save","display_name":"保存按钮","position":"保存任务","text":"保存"},
    {"op":"delete","qname":"interaction/system/platform/page/old"}
  ]

  交互元素的数据字段（text、label、required 等）可以直接写，也可以放在
  `properties` 对象里；create 还可以带 `children` 和 `at`。

常见错误：

  - 把数据库表、代码模块、接口、服务建成 page。
  - 把系统内部任务、日志、后台同步写成交互元素。
  - 一个页面只放一个按钮，把一次点击拆成一个页面。
  - 把按钮的 action、target、visible_when、enabled_when 写进元素字段。
  - Flow 只写“用户操作页面”，不写具体按钮和输入框。
  - Flow 的 elements 只列 page/dialog，不列实际交互的基本元素。
  - 给纯后台功能建 Flow。
  - 给交互元素写 style、颜色、尺寸、图标或 HTML。
  - 用 `--note` 代替字段，导致元素类型和内容无法判断。

完整示例：

  需求：

    RequirementSystem: requirement/system/task
    RequirementFunction: requirement/system/task/task/start

  交互：

    arche create interaction-system --name task \
      --requirement-system requirement/system/task --medium ui
    arche create interaction-page --parent interaction/system/task \
      --name task-list --display-name "任务列表页面" \
      --position "查看并启动任务"
    arche create interaction-button --parent interaction/system/task/page/task-list \
      --name start --display-name "启动按钮" \
      --position "启动选中的任务" --text "启动"
    arche update interaction/system/task \
      --entry interaction/system/task/page/task-list
    arche create interaction-flow --parent interaction/flow \
      --function requirement/system/task/task/start \
      --description "用户在任务列表选择一个待启动任务，点击启动按钮；成功后任务状态变为运行中，失败时在页面上显示错误。"
    arche update interaction/flow/start \
      --element interaction/system/task/page/task-list \
      --element interaction/system/task/page/task-list/element/start
    arche check interaction

  说明：

  - Flow 的 name 是 `start`，等于功能本地名。
  - Flow 的 elements 同时列页面和实际按钮，不只用页面代替。
  - 系统只有一个 entry，指到任务列表页面。
  - 界面行为写在 Flow；按钮元素只写文案和作用。
