interaction-link

  定位：
    跳转或打开内容的链接。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --text       链接文字，必填

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 链接打开或跳转到哪里，由 Flow 描述；不写 URL。

  创建：
    arche create interaction-link --parent <宿主> --name <name> \
      --display-name "查看详情链接" \
      --position <一句话作用> --text "查看详情"

  更新：
    arche update <link> --text "查看详情" [--position <一句话作用>]

