interaction-panel

  定位：
    页面或对话框内带标题的容器组。用于把相关内容分组；可以嵌套。它不是独立页面，
    也不是新的任务上下文。

  字段：
    --display-name   面板控件名称，必填；如“筛选条件面板”
    --position       一句话说明分组的作用，必填（`arche check interaction` 要求非空）
    --note           特殊状态或边界说明

  宿主：
    page、dialog 或另一个 panel（这是设计约定，不是检查项：`arche create` 和
    `arche check interaction` 都不按种类限制普通元素的宿主；放之前自己确认宿主种类）。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - children 只放 UI 元素或另一个 panel；不能形成循环。
      `arche check interaction` 检查同一父下 children 去重、command/mode 不能嵌套、子对象
      种类与宿主种类匹配，但**不**追踪 parent/children 链，环不会被报出来；写的时候自己
      保证不会绕回已经出现过的容器。
    - 不用 panel 表达页面跳转或新任务上下文。

  创建：
    arche create interaction-panel --parent <page|panel|dialog> \
      --name <name> --display-name <控件名称> --position <一句话作用>

  更新：
    arche update <panel> --display-name <控件名称> --position <一句话作用> [--note <说明>]

