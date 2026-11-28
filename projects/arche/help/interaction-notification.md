interaction-notification

  定位：
    系统向用户展示的短消息。

  字段：
    --position   一句话说明通知的用途
    --note       特殊状态或边界说明

  宿主：
    page、panel 或 dialog；不能是系统级独立对象。

  写法：
    - 标题和正文用 text 子元素，不用 display_name。
    - children 只放基础元素。
    - 不设 level；严重程度写在 position 或 notes。
    - 不设 duration、dismissible、placement、channel、anchor。

  创建：
    arche create interaction-notification --parent <page|panel|dialog> --name <name> \
      --position <一句话作用>

  更新：
    arche update <notification> --position <一句话作用> [--note <说明>]

