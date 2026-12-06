interaction-notification

  定位：
    系统向用户展示的短消息。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。

  宿主：
    page、panel 或 dialog；不能是系统级独立对象。

  写法：
    - display_name 写控件名称，如“保存成功通知”；标题和正文仍用 text 子元素。
    - children 只放基础元素。
    - 不设 level；严重程度写在 `--note`，position 只写用户在这里看到什么。
    - 不设 duration、dismissible、placement、channel、anchor。

  创建：
    arche create interaction-notification --parent <page|panel|dialog> --name <name> \
      --display-name "保存成功通知" \
      --position <一句话作用>

  更新：
    # --note 是整表替换：这里给出的备注就是全部备注，旧备注不会保留，
    # 要保留就必须全部重写。
    arche update <notification> --position <一句话作用> --note <说明>

