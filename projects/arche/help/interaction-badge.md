interaction-badge

  定位：
    短标记，例如数量、状态。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --text       短标记文字，必填
    --position   一句话说明标记的含义，必填（`arche check interaction` 要求非空）
    --note       特殊状态说明

  宿主：
    page、panel、dialog、menu、notification 或 tooltip。

  行内徽标（表格某一行上的数量/状态）没有独立对象位置：table 只接受 columns 与
  data_description，不能作为 badge 的 parent。这类标记写进 table 元素的 position
  或 note，不要建 badge。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 状态语义写在 text 或 notes；不设 tone、颜色。

  创建：
    arche create interaction-badge --parent <宿主> --name <name> \
      --display-name "未读徽标" \
      --position <一句话作用> --text "未读"

  更新：
    arche update <badge> --text "未读" [--position <一句话作用>]

