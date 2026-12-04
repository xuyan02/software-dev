interaction-radio-group

  定位：
    单选组。用于一组互斥选项。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label                 字段标签，必填
    --options-description   互斥选项，必填
    --required              是否必选；不填默认 false
    --default               固定设计默认选项
    --position              一句话说明这组选项让用户决定什么，必填（`arche check interaction` 要求非空）
    --note                  特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际接口选项；多选用 checkbox 或 select。

  创建：
    arche create interaction-radio-group --parent <宿主> --name <name> \
      --display-name "通知方式单选组" \
      --position <一句话作用> --label "通知方式" \
      --options-description "站内通知 / 邮件通知"

  更新：
    arche update <radio-group> --default "邮件通知"

