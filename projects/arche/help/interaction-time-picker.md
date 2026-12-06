interaction-time-picker

  定位：
    时间选择。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --format         时间格式，例如 `HH:mm`，必填
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --validation     允许的时间范围

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写具体时间；format 不用自然语言。

  创建：
    arche create interaction-time-picker --parent <宿主> --name <name> \
      --display-name "每日执行时间选择器" \
      --position <一句话作用> --label "每日执行时间" --format "HH:mm" \
      --required true

  更新：
    arche update <time-picker> --required false

