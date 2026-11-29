interaction-tooltip

  定位：
    解释某个元素的短提示。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --anchor     被解释元素的 qname，必填
    --position   一句话说明提示的内容
    --note       触发方式、显示时机或边界说明

  宿主：
    由 anchor 元素所在的容器决定；不单独写 host。

  写法：
    - anchor 必须指向同一系统中的交互对象。
    - children 只放基础元素，通常是 text 或 link。
    - 触发方式（hover/focus）和显示时机写在 notes 或 Flow。
    - display_name 写控件名称，如“保存按钮提示气泡”；不设 placement、delay、interactive。

  创建：
    arche create interaction-tooltip --parent <page|panel|dialog> --name <name> \
      --display-name "保存提示气泡" \
      --anchor <被解释元素> --position <一句话作用>

  更新：
    arche update <tooltip> --anchor <被解释元素> --position <一句话作用>

