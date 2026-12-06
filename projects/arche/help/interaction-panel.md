interaction-panel

  定位：
    页面或对话框内带标题的容器组。用于把相关内容分组；可以嵌套。它不是独立页面，
    也不是新的任务上下文。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --display-name   面板控件名称，必填；如“筛选条件面板”

  宿主：
    page、dialog 或另一个 panel。宿主种类由 `arche create` 与 `arche check interaction`
    校验：挂在 menu、notification、tooltip 或基础对象下会得到 “is not a page, panel
    or dialog”。

  写法：
    - children 只放基础对象或另一个 panel；不能形成循环。写的时候自己保证不会绕回
      已经出现过的容器。
    - 不用 panel 表达页面跳转或新任务上下文。

  创建：
    arche create interaction-panel --parent <page|panel|dialog> \
      --name <name> --display-name <控件名称> --position <一句话作用>

  更新：
    arche update <panel> --display-name <控件名称> --position <一句话作用> [--note <说明>]

