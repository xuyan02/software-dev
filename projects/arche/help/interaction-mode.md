interaction-mode

  定位：
    CLI 的持续交互会话。进入后显示固定提示，接受命令或自由输入，直到退出。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --prompt-text   持续等待输入时的提示，必填
    --command       可用的根 command qname；可重复
    --position      一句话说明模式做什么
    --note          特殊状态说明

  宿主：
    InteractionSystem；mode 是顶层对象，自动进入系统 top_level。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - commands 只列根 command，不列子命令；引用根命令时子命令隐式可用。
    - 一次性多步向导用 command + Flow，不建 mode。
    - 不设 exit、children、prompts。

  创建：
    arche create interaction-mode --parent interaction/system/<system> --name shell \
      --display-name "Shell 模式" \
      --position "持续接受命令。" --prompt-text "foundry> " \
      --command interaction/system/<system>/command/task \
      --command interaction/system/<system>/command/issue

  更新：
    arche update <mode> --prompt-text "foundry> " --command <根命令>

