interaction-mode

  定位：
    CLI 的持续交互会话。进入后显示固定提示，接受命令或自由输入，直到退出。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --prompt-text   持续等待输入时的提示，必填
    --command       可用的根 command qname；可重复（只写根命令）

  宿主：
    InteractionSystem，且该系统必须是 medium = cli；mode 是顶层对象，自动进入系统
    top_level。在 medium = ui 的系统下建 mode 会被 `arche check interaction` 判为
    「与 medium 不匹配」，所以先确认系统：`arche show interaction/system/<system>` 的
    medium。

  写法：
    - `--command` 只列根 command，不列子命令；引用根命令时子命令隐式可用。
    - 这些 qname 只是字符串：`arche check interaction` 不解析它们，拼错的、已删除的、
      指向子命令或别的交互系统的 qname 都会被静默接受。写之前用
      `arche show <qname> --format json` 确认它是本系统里的根 command。
    - 一次性多步向导用 command + Flow，不建 mode。
    - 不设 exit、children、prompts 等额外字段；持续提示只写 `--prompt-text`。

  创建：
    arche create interaction-mode --parent interaction/system/<system> --name shell \
      --display-name "Shell 模式" \
      --position "持续接受命令。" --prompt-text "foundry> " \
      --command interaction/system/<system>/command/task \
      --command interaction/system/<system>/command/issue

  更新：
    # --command 是整表替换：记录里只剩这一条命令，创建时给的其它根命令会消失，
    # 要保留就必须全部重写。
    arche update <mode> --prompt-text "foundry> " --command <根命令>
    # 保留 task 与 issue 两个根命令的写法：
    arche update <mode> --prompt-text "foundry> " \
      --command interaction/system/<system>/command/task \
      --command interaction/system/<system>/command/issue

