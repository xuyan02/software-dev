需求模块 RequirementModule

定义：围绕一个需求概念的一组功能，完成与该概念相关的功能闭环，例如“订单管理”
“测试流程”。

判断：

- 模块以一个需求概念为中心，例如账户、库存、订单；
- 模块内的功能共同完成这个概念的生命周期或闭环；
- 模块的名称和定位具有概括性，概括一个概念或闭环，不列举模块内的具体功能；
- 模块不是代码目录、技术模块或单个功能。

反例：把“utils”“服务层”或一个孤立功能当作需求模块。用“订单的创建、编辑和
删除”这类具体功能列举作为模块名称。

创建（一次传入全部字段）：

  arche create requirement-module --name <name> --parent <system> \
    --display-name "<模块名称>" \
    --position "<模块定位>"

修改：

  arche update <qname> \
    --display-name "<新模块名称>" \
    --position "<新模块定位>"

JSON 创建和更新：

  arche create requirement-module --name <name> --parent <system> --json module.json
  arche update <qname> --json module.json

  {
    "display_name": "账户管理",
    "position": "围绕账户概念，完成账户全生命周期管理"
  }

`--json` 的输入契约（路径/stdin/对象、JSON 最后应用、`fields` 的形状）见
`arche help fields`。

字段顺序：

  display_name
  position
  functions

display_name  String
  含义：模块的用户可见名称，例如“订单管理”“测试流程”“账户管理”。
  写法：智能体必须为模块起一个简短、稳定、有概括性的业务名称；名称概括一个
        需求概念或闭环，不列举模块内的具体功能；不用 qname key、技术模块名或
        “模块1”这类占位名。
  正例：订单管理；测试流程；账户管理；库存管理。
  反例：订单的创建、编辑和删除；创建订单、编辑订单、删除订单；account-management；
        RequirementModule；模块1。
  约束：name 是 qname 的本地 key；display_name 用于目录树和页面展示，同一系统
        内保持唯一和稳定；名称和 position 都不能是功能清单。

position  DocumentText
  含义：模块的简要定位，说明它围绕什么概念、完成什么闭环。
  写法：一句话写清“围绕<概念>，完成<生命周期或闭环>”；概括这个概念的范围和
        闭环，不逐项列举内部功能、接口、数据库或实现方式。
  正例：围绕账户概念，完成账户全生命周期管理。
        围绕订单概念，完成订单从创建到完成或取消的全过程。
        围绕测试概念，完成测试流程的组织与闭环。
  反例：创建账户、授权、停用和删除账户。包含创建订单、编辑订单和删除订单。
        调用 AccountService。account 表管理。
  约束：functions 必须围绕 position 描述的概念和闭环；position 只概括，不列举
        具体功能；跨模块交接要与相关模块的 position 一致。

functions  ObjectList<RequirementFunction>（自动）
  含义：这个模块包含的需求功能。
  写法：用 `arche create requirement-function --parent <module>` 创建，不手工写这个
        字段；按功能在概念闭环中的先后或重要性排列。创建命令的完整参数形状与按
        type 的 inputs/outputs/effects 必填矩阵见 `arche help requirement-function`
        （operation 必须带 `--output` 与 `--effect`，否则过不了 `arche check`）。
  正例：
    arche create requirement-function --name create-account \
      --parent requirement/system/warehouse-android/account-management \
      --display-name "创建账户" --type operation --position "创建一个新账户" \
      --output "创建账户是否成功" --effect "产生一条新账户"
  反例：手工把功能 qname 写进字段；把交互建在模块下；一个功能横跨多个模块。
  约束：每个功能必须属于一个模块，并至少被一个故事覆盖；模块的功能合起来应能
        完成 position 描述的概念闭环。

示例：

  arche create requirement-module --name account-management \
    --parent requirement/system/warehouse-android \
    --display-name "账户管理" \
    --position "围绕账户概念，完成账户全生命周期管理"
  arche create requirement-function --name create-account \
    --parent requirement/system/warehouse-android/account-management \
    --display-name "创建账户" --type operation --position "创建一个新账户" \
    --output "创建账户是否成功" --effect "产生一条新账户"
