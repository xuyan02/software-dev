interaction-combobox

  定位：
    可搜索的下拉选择。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label                 字段标签，必填
    --options-description   可选范围和数据来源，必填
    --multiple              是否多选；不填默认 false
    --required              是否必填；不填默认 false
    --default               固定设计默认值
    --placeholder           空值提示，可选

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 与 select 相同，但允许用户输入搜索；不写 searchable 字段。
    - 不写实际成员列表。

  创建：
    arche create interaction-combobox --parent <宿主> --name <name> \
      --display-name "执行者组合框" \
      --position <一句话作用> --label "执行者" \
      --options-description "当前项目成员。" --required true

  更新：
    arche update <combobox> --options-description <范围>

