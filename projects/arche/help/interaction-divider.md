interaction-divider

  定位：
    视觉分隔线。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --orientation    horizontal 或 vertical；不填默认 horizontal
    --position       一句话说明分隔什么，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog、menu 或 notification。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 只用于视觉分隔，不承载业务含义；不替代 panel 标题。

  创建：
    arche create interaction-divider --parent <宿主> --name <name> \
      --display-name "表单与操作区分隔线" \
      --position "分隔表单区和操作区。"

  更新：
    arche update <divider> --orientation vertical

