interaction-avatar

  定位：
    用户或对象头像。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --position   说明显示谁的头像，必填（`arche check interaction` 要求非空）
    --note       替代文本和无头像时的回退

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写 source、URL、alt 字段。

  创建：
    arche create interaction-avatar --parent <宿主> --name <name> \
      --display-name "当前用户头像" \
      --position "显示当前用户头像。" --note "没有头像时显示姓名首字母。"

  更新：
    arche update <avatar> --position <说明> --note <回退说明>

