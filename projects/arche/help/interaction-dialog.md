interaction-dialog

  定位：
    需要用户集中注意力的短任务或确认。可以模态，也可以非模态。它不是页面的内容区，
    也不是页面的一部分。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --display-name   对话框控件名称，必填；如“确认删除对话框”
    --position       一句话说明对话框让用户完成什么，必填（`arche check interaction`
                     要求非空）
    --modal          true 模态，false 非模态；省略时记录里写 `true`（布尔字段，
                     没有 `null` 态，省略不是未记录），要非模态必须写 `--modal false`

  宿主：
    InteractionSystem，且该系统必须是 medium = ui：ui 系统的 top_level 只允许 page 与
    dialog（cli 系统只允许 command 与 mode），在 medium = cli 的系统下建 dialog 会被
    `arche check interaction` 判为「与 medium 不匹配」。先确认系统：
    `arche show interaction/system/<system>` 的 medium。
    dialog 是顶层对象，自动进入系统 top_level。

  写法：
    - children 只放 UI 元素或 panel。
    - 用于确认、短表单、集中决策；不要用 dialog 承载完整页面或长流程。
    - 触发 dialog 的元素和打开条件写在 Flow。

  创建：
    arche create interaction-dialog --parent interaction/system/<system> \
      --name <name> --display-name <控件名称> --position <一句话作用> \
      --modal true|false

  更新：
    arche update <dialog> --display-name <控件名称> --modal true|false

