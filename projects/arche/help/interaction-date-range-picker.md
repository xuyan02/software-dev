interaction-date-range-picker

  定位：
    日期范围选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --format         日期格式，例如 `YYYY-MM-DD`，必填
    --required       是否必填；不填默认 false
    --validation     范围规则和错误提示
    --position       一句话说明字段让用户选择什么范围，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写具体开始/结束日期；不用两个无关联的 date-picker 代替。

  创建：
    arche create interaction-date-range-picker --parent <宿主> --name <name> \
      --display-name "统计周期选择器" \
      --position <一句话作用> --label "统计周期" --format "YYYY-MM-DD" \
      --validation "结束日期不能早于开始日期。"

  更新：
    arche update <date-range-picker> --validation <规则>

