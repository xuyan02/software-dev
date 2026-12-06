交互系统 InteractionSystem

定义：

  InteractionSystem 是一个 RequirementSystem 在交互空间中的对应物。它表示这个需求
  系统通过什么形态与用户交互，以及用户从哪个对象进入这个系统。

  InteractionSystem 不是代码应用，不是页面集合，也不是部署单元。它的边界由对应的
  RequirementSystem 决定：需求系统是什么，交互系统就覆盖什么。一个需求系统只能有
  一个交互系统，不能把一个需求系统拆成多个交互系统，也不能让多个需求系统共用一个
  交互系统。

  UI 和 CLI 是不同形态。同一产品同时有 UI 和 CLI 时，需求空间必须已经拆成两个
  RequirementSystem，交互空间也对应两个 InteractionSystem；不要用一个 medium 同时
  表达两种形态。

创建：

  arche create interaction-system --name <name> \
    --requirement-system requirement/system/<name> \
    --medium ui|cli

  `name` 必须与对应的 RequirementSystem 同名；`requirement-system` 必须指向已存在的
  RequirementSystem；`medium` 只能是 `ui` 或 `cli`。

修改：

  arche update interaction/system/<name> \
    --entry <qname> \
    --requirement-system requirement/system/<name> \
    --medium ui|cli

  只传要改的字段。`name` 是 qname 的本地 key，通常不改；改名时应同时改需求系统和
  交互系统，避免 qname 不一致。

字段顺序：

  name
  requirement_system
  medium
  top_level
  entry

name  SymbolHash
  含义：交互系统的本地名，也是 qname 的最后一段。
  写法：从对应 RequirementSystem 的 name 原样复制，不翻译、不改写、不加前缀。
  正例：
    requirement/system/task       <-> interaction/system/task
    requirement/system/command-line <-> interaction/system/command-line
  反例：task-ui、task-interaction、task-system（改变了需求系统名）。
  约束：必须能在需求空间找到同名 RequirementSystem；同一项目内不能有两个交互系统
        使用同一个需求系统。

requirement_system  SymbolHash
  含义：这个交互系统对应的需求系统。
  写法：写 RequirementSystem 的 qname，例如 `requirement/system/task`。
  正例：requirement/system/warehouse-android。
  反例：requirement/story/...、requirement/function/...、只写本地名。
  约束：必须指向 RequirementSystem；必须与 name 对应同一个系统；一一对应，不能有
        孤儿或重复。

medium  u8
  含义：这个交互系统的形态。
  写法：只选一个：
    ui    图形界面
    cli   命令行工具
  正例：ui；cli。
  反例：mixed；web；desktop；手机应用（这些不是 medium）。
  约束：medium 决定顶层对象和下级对象类型：
    ui    顶层只能是 page、dialog；下级只能是 UI 对象
    cli   顶层只能是根 command、mode；下级只能是 command
  同一产品同时有 UI 和 CLI 时，拆成两个需求系统、两个交互系统。

top_level  Vec<ObjectHash>
  含义：这个交互系统所有的顶层交互对象。
  写法：由创建命令自动维护，不手工写。
    - 所有 page 都必须进入 top_level。
    - 所有 dialog 都必须进入 top_level。
    - CLI 的根 command、mode 进入 top_level。
    - panel、menu、notification、tooltip、基础元素不进入 top_level。
    - CLI 子命令不进入 top_level，挂在父 command 下。
  正例：
    interaction/system/task/page/task-list
    interaction/system/task/page/task-detail
    interaction/system/task/dialog/confirm-start
  反例：把 panel 放进 top_level；把 CLI 子命令放进 top_level；漏掉某个 page。
  约束：top_level 必须包含全部 page 和 dialog；对象类型必须与 medium 一致。

entry  SymbolHash
  含义：用户启动系统时进入的那个交互对象。
  写法：写一个当前系统中的用户可感知交互对象 qname。它不必是 top_level 对象，
        可以指向嵌套元素；但不能指向 Flow、FlowDirectory、Root、System 等结构对象。
  正例（系统名段与 RequirementSystem 同名，没有固定的 `cli` 段）：
    interaction/system/task/page/task-list
    interaction/system/command-line/command/task
    interaction/system/command-line/mode/shell
  反例：interaction/flow/start（Flow 不是交互对象）；空值；系统外对象。
  约束：一个交互系统只有一个 entry；entry 必须存在；entry 指向的对象必须属于当前
        系统。多入口场景不再结构化，其他启动方式写在 Flow 的 description 中。

不保留的字段：

  display_name    与 RequirementSystem 一一对应，直接使用需求系统的 display_name
  position        与 RequirementSystem 一一对应，不重复需求系统的定位；需要说明
                  形态时用 medium，具体对象的作用写在各级交互对象的 position
  app_form        属于需求系统；交互系统只关心 medium
  users           从需求系统派生；元素和 Flow 自己引用用户
  modules         属于需求空间
  functions       属于需求空间；Flow 通过 function 引用
  stories         属于需求空间
  flows           Flow 统一挂在 interaction/flow 下，不挂在 system 下
  entries / entry_points  已删除，只保留单个 entry
  InteractionSystemEntry  已删除，不再有桌面/托盘/通知面板宿主对象

检查：

  arche check interaction

  与本对象相关的检查：
    - requirement_system 存在且是 RequirementSystem
    - requirement_system 与 name 对应同一个需求系统
    - medium 是 ui 或 cli
    - top_level 包含全部 page 和 dialog（设计约定，检查器不检查是否漏放）
    - top_level 成员类型与 medium 一致
    - entry 存在且属于当前系统

示例：

  arche create interaction-system --name task \
    --requirement-system requirement/system/task --medium ui

  arche update interaction/system/task \
    --entry interaction/system/task/page/task-list

  arche check interaction

常见错误：

  - 一个 RequirementSystem 建了两个 InteractionSystem。
  - 两个 RequirementSystem 共用一个 InteractionSystem。
  - 用 medium 表达“先 UI 后 CLI”或“同一系统多形态”。
  - 把代码仓库、服务、SDK 当成交互系统。
  - 把 entry 写成需求对象或 Flow。
  - 漏掉某个 page 的 top_level。
  - 把 panel、menu、notification、tooltip 放进 top_level。
  - 把 CLI 子命令放进 top_level。
