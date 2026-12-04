interaction-date-picker

  定位：
    日期选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --format         日期格式，例如 `YYYY-MM-DD`，必填
    --required       是否必填；不填默认 false
    --validation     允许的日期范围或规则
    --position       一句话说明字段让用户选择什么，必填（`arche check interaction` 要求非空）
    --note           默认日期规则、特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写具体日期；默认规则写在 note。

  创建：
    arche create interaction-date-picker --parent <宿主> --name <name> \
      --display-name "截止日期选择器" \
      --position <一句话作用> --label "截止日期" --format "YYYY-MM-DD" \
      --validation "只能选择今天或之后的日期。"

  更新：
    arche update <date-picker> --format "YYYY/MM/DD"

