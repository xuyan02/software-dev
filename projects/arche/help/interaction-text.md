interaction-text

  定位：
    静态文本或文案模板。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --content    静态文本或明确的文案模板，必填

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  写法：
    - 动态值用 `{field}` 形式表达，例如 `{user.display_name}`；不写接口或查询。
    - 不写 style、颜色、字号。

  创建：
    arche create interaction-text --parent <宿主> --name <name> \
      --display-name "空状态提示文本" \
      --position <一句话作用> --content "暂无任务。"

  更新：
    arche update <text> --content "暂无任务。" [--position <一句话作用>]

