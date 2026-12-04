interaction-image

  定位：
    图片占位。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --position   说明显示什么图片，必填（`arche check interaction` 要求非空）
    --note       替代文本和没有图片时的回退

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写 source、URL、alt 字段；地址在设计阶段不可知。
    - 替代文本写在 note，例如“替代文本：项目封面：{project.name}。”

  创建：
    arche create interaction-image --parent <宿主> --name <name> \
      --display-name "项目封面图片" \
      --position "显示项目封面图。" --note "替代文本：项目封面：{project.name}。"

  更新：
    arche update <image> --position <说明> --note <替代文本>

