interaction-date-range-picker

  定位：
    日期范围选择。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --format         日期格式，例如 `YYYY-MM-DD`，必填
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --validation     范围规则和错误提示

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写具体开始/结束日期；不用两个无关联的 date-picker 代替。

  创建：
    arche create interaction-date-range-picker --parent <宿主> --name <name> \
      --display-name "统计周期选择器" \
      --position <一句话作用> --label "统计周期" --format "YYYY-MM-DD" \
      --validation "结束日期不能早于开始日期。"

  更新：
    arche update <date-range-picker> --validation <规则>

