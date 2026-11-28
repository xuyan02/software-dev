interaction-badge

  定位：
    短标记，例如数量、状态。

  字段：
    --text       短标记文字，必填
    --position   一句话说明标记的含义
    --note       特殊状态说明

  宿主：
    page、panel、dialog、menu、notification、tooltip 或 table 行内。

  写法：
    - 状态语义写在 text 或 notes；不设 tone、颜色。

  创建：
    arche create interaction-badge --parent <宿主> --name <name> \
      --position <一句话作用> --text <标记文字>

  更新：
    arche update <badge> --text <标记文字> [--position <一句话作用>]

