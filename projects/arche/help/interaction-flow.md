交互流程 InteractionFlow

定义：

  InteractionFlow 描述一个有用户可见交互的 RequirementFunction 怎样经过界面或
  命令行完成。它回答：用户从什么状态开始、看到哪些页面和元素、做了哪些操作、
  得到什么结果、失败和分支怎样处理。

  Flow 是文字文档，不写成可执行流程、状态机、界面跳转配置或条件表达式；只写
  用户可观察的过程、结果和分支。

  Flow 只存在于 interaction/flow 下，不属于 InteractionSystem。Flow 通过 function
  字段指向需求功能，通过 elements 字段引用实际交互对象。

判断是否建 Flow：

  1. 功能有用户可见的交互对象。
     用户能看到页面、对话框、面板、菜单、通知、提示层、按钮、输入框、表格，
     或能执行命令、进入模式，才建 Flow。

  2. 功能没有用户可见交互，不建 Flow。
     定时归档、后台同步、内部重算、写无人查看的日志等纯后台功能，不进入交互设计。
     它们的行为由 RequirementFunction 的 effects 描述，不建空 elements 的 Flow。

  3. 每个有用户可见交互的功能恰好一个 Flow。
     不能漏，不能重复；Flow 的 function 必须唯一。

字段顺序：

  name
  function
  elements
  description

name  SymbolHash
  含义：Flow 的本地名，也是 qname 的最后一段。
  写法：必须等于对应 RequirementFunction 的 name，原样复制，不翻译、不改写、
        不加 `-flow` 后缀。
  正例：
    requirement/system/task/task/start  ->  Flow name = start
    requirement/system/task/task/cancel ->  Flow name = cancel
  反例：start-flow、启动任务、startTask。
  约束：name 必须等于 function 的本地名；qname 最后一段必须等于 name；同一父目录下
        不能与其他 Flow 或 Directory 重名。

function  SymbolHash
  含义：这个 Flow 对应的需求功能。
  写法：写 RequirementFunction 的 qname，例如
        `requirement/system/task/task/start`。
  正例：requirement/system/task/task/start。
  反例：写 RequirementModule、RequirementStory 或只写本地名。
  约束：必须存在且是 RequirementFunction；功能所属系统必须对应本交互系统；每个功能
        最多一个 Flow。

elements  Vec<ObjectHash>
  含义：这个 Flow 中用户实际看到或操作的交互对象。
  写法：列出用户在这个流程中实际发生交互的页面、容器和基本元素。必须细化到基本
        元素，例如用户点了按钮就写按钮，输入了就写输入框，执行了命令就写 command。
  正例：
    interaction/system/task/page/task-list
    interaction/system/task/page/task-list/element/start
    interaction/system/task/page/task-list/element/task-table
    interaction/system/task/dialog/confirm-start
  反例：只列 page；只列 dialog；列一堆没有被用户操作的装饰元素；
        列 Flow、FlowDirectory、Root、System 等结构对象。
  约束：
    - 至少一项。
    - 至少包含一个非容器交互对象，例如按钮、输入框、表格、command、mode。
    - Page、Panel、Dialog、Menu、Notification、Tooltip 可以列，但不能代替具体元素。
    - 所有引用必须属于同一交互系统。
    - 不在 elements 中的页面和元素，不作为这个 Flow 的实际交互对象。

description  String
  含义：用文字描述整个流程。
  写法：按用户实际经历的顺序写清：
    1. 触发和前置状态：用户在什么界面、什么条件下开始。
    2. 用户看到的界面和元素：哪些页面、对话框、面板、菜单、通知、提示层。
    3. 用户的动作：点击哪个按钮、在哪个输入框输入、选择哪个选项、执行哪条命令。
    4. 系统的可观察结果：页面变化、状态变化、提示、通知、命令输出。
    5. 失败和分支：校验失败、权限不足、状态冲突、外部依赖失败、取消、拒绝时，
       用户看到什么、怎样恢复。
    6. 结束状态：流程结束时用户处在什么状态。
  正例：
    用户在任务列表选择一个待启动任务，点击“启动”按钮。启动成功后页面显示
    “运行中”，任务行出现停止按钮；任务已在运行时显示错误提示，用户可刷新后
    重新操作；没有启动权限时不显示启动按钮。
  反例：
    用户操作页面。
    用户点击按钮。
    系统处理。
    调用 startTask() 接口，把 status 改成 running。
  约束：
    - description 必须非空。
    - 不写表达式、脚本、伪代码、接口名、数据库字段、HTML/CSS。
    - 不把操作细化成可执行动作对象；只用自然语言描述。
    - 可以在 description 中写显示条件和分支，但不要写成可解析的条件 DSL。
    - Flow 的文字是行为事实；元素的 position/notes 是摘要；矛盾时以 Flow 为准。

Flow 目录 InteractionFlowDirectory：

  定义：Flow 的组织目录，不是用户可感知的交互对象。
  用途：按系统、模块、功能组等组织 Flow；目录可以嵌套。
  创建：
    arche create interaction-flow-directory --parent interaction/flow --name <name>
    arche create interaction-flow-directory --parent interaction/flow/task --name <group>
  规则：
    - 目录名可以自由组织，不强制按系统或模块命名。
    - 同一父节点下目录名和 Flow 名不能重复。
    - 不能形成循环。
    - 目录不设 description、position、notes。
    - Flow 可以直接挂在 interaction/flow 下，也可以放进目录。
    - 同一系统有同名功能时，用目录区分；Flow 的 name 仍等于功能名。

创建 Flow：

  arche create interaction-flow --parent interaction/flow \
    --function requirement/system/<system>/<module>/<function> \
    --description "<完整流程文字>"

  创建后设置 elements：

  arche update interaction/flow/<name> \
    --element <page-qname> \
    --element <element-qname> \
    --element <dialog-qname>

  修改 description：

  arche update interaction/flow/<name> --description "<新流程文字>"

  `--element` 可以重复；update 时传任意一个 `--element` 就替换整个 elements 列表，
  不追加。

qname 示例：

  interaction/flow/start
  interaction/flow/task/start
  interaction/flow/task/cancel
  interaction/flow/issue/create

  对应：
    Function task/start   -> Flow interaction/flow/task/start，name = start
    Function task/cancel  -> Flow interaction/flow/task/cancel，name = cancel
    Function issue/create -> Flow interaction/flow/issue/create，name = create

检查：

  arche check interaction

  与 Flow 相关的检查：
    - name 等于 function 的本地名
    - qname 最后一段等于 name
    - function 存在且是 RequirementFunction
    - 每个 Flow 的 function 互不重复（同一功能有第二个 Flow 会报 duplicate）
    注意「每个有交互的功能恰好一个 Flow」只有重复方向被检查：没有任何检查遍历
    RequirementFunction 去问它「有没有 Flow」，所以漏掉一个功能的 Flow 不会被
    `arche check interaction` 发现，只能靠评审。
    - elements 非空，至少一个非容器基本元素
    - elements 引用存在且属于本 Flow 的交互系统：Flow 自己的 qname 在 interaction/flow 下，
      所属系统由 function 的 RequirementSystem 决定（该系统对应的 InteractionSystem 的
      requirement_system 字段），elements 必须落在同一个系统里。
      这一条只在能推导出系统时生效：Flow 的 function 属于一个**没有对应 InteractionSystem**
      的需求系统时（交互侧还没建这个系统），跨系统引用不会被报出来。
    - description 非空
    - Flow 和 FlowDirectory 不形成循环
    - 同一父节点下 Flow 名和 Directory 名不重复

完整示例：

  arche create interaction-system --name task \
    --requirement-system requirement/system/task --medium ui

  arche create interaction-page --parent interaction/system/task \
    --name task-list --display-name "任务列表页面" \
    --position "查看并启动任务"

  arche create interaction-table \
    --parent interaction/system/task/page/task-list \
    --name task-table --display-name "任务表格" \
    --position "显示任务列表" \
    --column 任务 --column 状态 \
    --data-description "当前项目的任务。" --selection single

  arche create interaction-button \
    --parent interaction/system/task/page/task-list \
    --name start --display-name "启动按钮" \
    --position "启动选中的任务" --text "启动"

  # entry 必填：不设入口时 `arche check interaction` 报
  # interaction/system/task.entry: missing
  arche update interaction/system/task \
    --entry interaction/system/task/page/task-list

  arche create interaction-flow --parent interaction/flow \
    --function requirement/system/task/task/start \
    --description "用户在任务列表选择一个待启动任务，点击启动按钮；成功后任务状态变为运行中，失败时在页面上显示错误。"

  arche update interaction/flow/start \
    --element interaction/system/task/page/task-list \
    --element interaction/system/task/page/task-list/element/task-table \
    --element interaction/system/task/page/task-list/element/start

  arche check interaction

常见错误：

  - 给纯后台功能建 Flow。
  - 一个功能建多个 Flow，或多个功能共用一个 Flow。
  - Flow 的 name 不是功能名。
  - elements 只列页面，不列用户实际操作的按钮和输入框。
  - elements 列了没有被用户操作的装饰元素。
  - description 只写“用户操作页面”，没有结果和分支。
  - description 写成接口调用、数据库更新或状态机。
  - 把 Flow 挂在 InteractionSystem 下。
  - 用 FlowDirectory 表达业务层级，而不是组织文档。
