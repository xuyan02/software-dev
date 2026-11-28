interaction-menu

  定位：
    从页面、面板或对话框上浮出的操作列表。

  字段：
    --position   一句话说明菜单的用途
    --note       特殊状态或边界说明

  宿主：
    page、panel 或 dialog；不进入 top_level。

  写法：
    - 菜单的标题或分组标题用 text 子元素，不用 display_name。
    - children 只放基础元素，例如 button、link、divider。
    - 触发菜单的元素和操作写在 Flow。
    - 不设 anchor、selection、multiple、placement。

  创建：
    arche create interaction-menu --parent <page|panel|dialog> --name <name> \
      --position <一句话作用>

  更新：
    arche update <menu> --position <一句话作用> [--note <说明>]

