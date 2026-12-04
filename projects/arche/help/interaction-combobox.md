interaction-combobox

  定位：
    可搜索的下拉选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label                 字段标签，必填
    --options-description   可选范围和数据来源，必填
    --multiple              是否多选；不填默认 false
    --required              是否必填；不填默认 false
    --default               固定设计默认值
    --placeholder           空值提示，可选
    --position              一句话说明字段让用户选择什么，必填（`arche check interaction` 要求非空）
    --note                  特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 与 select 相同，但允许用户输入搜索；不写 searchable 字段。
    - 不写实际成员列表。

  创建：
    arche create interaction-combobox --parent <宿主> --name <name> \
      --display-name "执行者组合框" \
      --position <一句话作用> --label "执行者" \
      --options-description "当前项目成员。" --required true

  更新：
    arche update <combobox> --options-description <范围>

