interaction-radio-group

  定位：
    单选组。用于一组互斥选项。

  字段：
    --label                 字段标签，必填
    --options-description   互斥选项，必填
    --required              是否必选；不填默认 false
    --default               固定设计默认选项
    --position              一句话说明这组选项让用户决定什么
    --note                  特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际接口选项；多选用 checkbox 或 select。

  创建：
    arche create interaction-radio-group --parent <宿主> --name <name> \
      --position <一句话作用> --label "通知方式" \
      --options-description "站内通知 / 邮件通知"

  更新：
    arche update <radio-group> --default "邮件通知"

