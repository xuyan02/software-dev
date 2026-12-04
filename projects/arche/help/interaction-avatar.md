interaction-avatar

  定位：
    用户或对象头像。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --position   说明显示谁的头像，必填
    --note       替代文本和无头像时的回退

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 不写 source、URL、alt 字段。

  创建：
    arche create interaction-avatar --parent <宿主> --name <name> \
      --display-name "当前用户头像" \
      --position "显示当前用户头像。" --note "没有头像时显示姓名首字母。"

  更新：
    arche update <avatar> --position <说明> --note <回退说明>

