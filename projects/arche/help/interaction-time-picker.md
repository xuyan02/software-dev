interaction-time-picker

  定位：
    时间选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --format         时间格式，例如 `HH:mm`，必填
    --required       是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --validation     允许的时间范围
    --position       一句话说明字段让用户选择什么，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写具体时间；format 不用自然语言。

  创建：
    arche create interaction-time-picker --parent <宿主> --name <name> \
      --display-name "每日执行时间选择器" \
      --position <一句话作用> --label "每日执行时间" --format "HH:mm" \
      --required true

  更新：
    arche update <time-picker> --required false

