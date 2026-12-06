interaction-divider

  定位：
    视觉分隔线。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --orientation    horizontal 或 vertical；省略时记录里是 `null`（不是 horizontal），
                     要表示水平必须显式写 `--orientation horizontal`

  宿主：
    page、panel、dialog、menu 或 notification。

  写法：
    - 只用于视觉分隔，不承载业务含义；不替代 panel 标题。

  创建：
    arche create interaction-divider --parent <宿主> --name <name> \
      --display-name "表单与操作区分隔线" \
      --position "分隔表单区和操作区。"

  更新：
    arche update <divider> --orientation vertical

