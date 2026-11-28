interaction-link

  定位：
    跳转或打开内容的链接。

  字段：
    --text       链接文字，必填
    --position   一句话说明链接打开什么
    --note       特殊状态说明

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 链接打开或跳转到哪里，由 Flow 描述；不写 URL。

  创建：
    arche create interaction-link --parent <宿主> --name <name> \
      --position <一句话作用> --text <链接文字>

  更新：
    arche update <link> --text <链接文字> [--position <一句话作用>]

