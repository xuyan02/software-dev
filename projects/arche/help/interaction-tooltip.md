interaction-tooltip

  定位：
    解释某个元素的短提示。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --anchor     被解释元素的 qname，必填
    --note       类型补充：还记录触发方式（hover/focus）与显示时机；其余语义见公共字段

  宿主：
    page、panel 或 dialog；不单独写 host 字段，parent 就是宿主。
    `arche create interaction-tooltip` 会拒绝不存在的宿主与非 page/panel/dialog 的宿主。

  写法：
    - anchor 必须指向同一交互系统中的交互对象（创建与 `arche check interaction` 都校验）。
    - children 只放基础元素，通常是 text 或 link。
    - 触发方式（hover/focus）和显示时机写在 `--note` 或 Flow。
    - display_name 写控件名称，如“保存按钮提示气泡”；不设 placement、delay、interactive。

  创建：
    arche create interaction-tooltip --parent <page|panel|dialog> --name <name> \
      --display-name "保存提示气泡" \
      --anchor <被解释元素> --position <一句话作用>

  更新：
    arche update <tooltip> --anchor <被解释元素> --position <一句话作用>

