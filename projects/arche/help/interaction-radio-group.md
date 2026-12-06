interaction-radio-group

  定位：
    单选组。用于一组互斥选项。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label                 字段标签，必填
    --options-description   互斥选项，必填
    --required              是否必选；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --default               固定设计默认选项

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际选项值；多选用 checkbox 或 select。

  创建：
    arche create interaction-radio-group --parent <宿主> --name <name> \
      --display-name "通知方式单选组" \
      --position <一句话作用> --label "通知方式" \
      --options-description "站内通知 / 邮件通知"

  更新：
    arche update <radio-group> --default "邮件通知"

