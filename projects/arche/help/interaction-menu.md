interaction-menu

  定位：
    从页面、面板或对话框上浮出的操作列表。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --position   一句话说明菜单的用途，必填（`arche check interaction` 要求非空）
    --note       特殊状态或边界说明

  宿主：
    page、panel 或 dialog；不进入 top_level。`arche check interaction` 会检查这一条
    （menu/notification/tooltip 的宿主必须是 page/panel/dialog），挂错宿主会被报出来。

  写法：
    - display_name 写控件名称，如“更多操作菜单”；菜单里显示的标题仍用 text 子元素。
    - children 只放基础元素，例如 button、link、divider。
    - 触发菜单的元素和操作写在 Flow。
    - 不设 anchor、selection、multiple、placement。

  创建：
    arche create interaction-menu --parent <page|panel|dialog> --name <name> \
      --display-name "更多操作菜单" \
      --position <一句话作用>

  更新：
    arche update <menu> --position <一句话作用> [--note <说明>]

