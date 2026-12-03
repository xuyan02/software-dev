interaction-dialog

  定位：
    需要用户集中注意力的短任务或确认。可以模态，也可以非模态。它不是页面的内容区，
    也不是页面的一部分。

  字段：
    --display-name   对话框控件名称，必填；如“确认删除对话框”
    --position       一句话说明对话框让用户完成什么
    --modal          可选：true 模态（缺省），false 非模态
    --note           特殊状态或边界说明

  宿主：
    InteractionSystem；dialog 是顶层对象，自动进入系统 top_level。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - children 只放 UI 元素或 panel。
    - 用于确认、短表单、集中决策；不要用 dialog 承载完整页面或长流程。
    - 触发 dialog 的元素和打开条件写在 Flow。

  创建：
    arche create interaction-dialog --parent interaction/system/<system> \
      --name <name> --display-name <控件名称> --position <一句话作用> \
      --modal true|false

  更新：
    arche update <dialog> --display-name <控件名称> --modal true|false

