interaction-panel

  定位：
    页面或对话框内带标题的容器组。用于把相关内容分组；可以嵌套。它不是独立页面，
    也不是新的任务上下文。

  字段：
    --display-name   组标题，必填
    --position       一句话说明分组的作用
    --note           特殊状态或边界说明

  宿主：
    page、dialog 或另一个 panel。

  写法：
    - children 只放 UI 元素或另一个 panel；不能形成循环。
    - 不用 panel 表达页面跳转或新任务上下文。

  创建：
    arche create interaction-panel --parent <page|panel|dialog> \
      --name <name> --display-name <标题> --position <一句话作用>

  更新：
    arche update <panel> --display-name <标题> --position <一句话作用> [--note <说明>]

