interaction-badge

  定位：
    短标记，例如数量、状态。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --text       短标记文字，必填

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  行内徽标（表格某一行上的数量/状态）没有独立对象位置：table 不能作为 badge 的
  parent（table 自己的 `--selection` 只描述表格的行选择）。这类标记写进 table 元素的
  `--position` 或 `--note`，不要建 badge。

  写法：
    - 状态语义写在 `--text` 或 `--note`；不设 tone、颜色。

  创建：
    arche create interaction-badge --parent <宿主> --name <name> \
      --display-name "未读徽标" \
      --position <一句话作用> --text "未读"

  更新：
    arche update <badge> --text "未读" [--position <一句话作用>]

