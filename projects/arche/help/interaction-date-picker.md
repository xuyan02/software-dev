interaction-date-picker

  定位：
    日期选择。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --format         日期格式，例如 `YYYY-MM-DD`，必填
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --validation     允许的日期范围或规则
    --note           默认日期规则、特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写具体日期；默认规则写在 note。

  创建：
    arche create interaction-date-picker --parent <宿主> --name <name> \
      --display-name "截止日期选择器" \
      --position <一句话作用> --label "截止日期" --format "YYYY-MM-DD" \
      --validation "只能选择今天或之后的日期。"

  更新：
    arche update <date-picker> --format "YYYY/MM/DD"

