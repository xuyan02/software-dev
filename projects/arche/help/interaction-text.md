interaction-text

  定位：
    静态文本或文案模板。

  字段：
    --content    静态文本或明确的文案模板，必填
    --position   一句话说明这段文字的作用
    --note       特殊状态说明

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 动态值用 `{field}` 形式表达，例如 `{user.display_name}`；不写接口或查询。
    - 不写 style、颜色、字号。

  创建：
    arche create interaction-text --parent <宿主> --name <name> \
      --position <一句话作用> --content <文本>

  更新：
    arche update <text> --content <文本> [--position <一句话作用>]

