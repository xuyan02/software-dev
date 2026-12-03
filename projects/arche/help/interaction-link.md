interaction-link

  定位：
    跳转或打开内容的链接。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --text       链接文字，必填
    --position   一句话说明链接打开什么，必填（`arche check interaction` 要求非空）
    --note       特殊状态说明

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 链接打开或跳转到哪里，由 Flow 描述；不写 URL。

  创建：
    arche create interaction-link --parent <宿主> --name <name> \
      --display-name "查看详情链接" \
      --position <一句话作用> --text "查看详情"

  更新：
    arche update <link> --text "查看详情" [--position <一句话作用>]

