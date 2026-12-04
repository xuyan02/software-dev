interaction-select

  定位：
    下拉单选或多选。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label                 字段标签，必填
    --options-description   固定选项或数据来源，必填
    --multiple              是否多选；不填默认 false
    --required              是否必填；不填默认 false
    --default               固定设计默认值
    --placeholder           空值提示，可选
    --position              一句话说明字段让用户选择什么，必填（`arche check interaction` 要求非空）
    --note                  特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - options_description 写固定选项或数据来源；不写运行时选项数组。

  创建：
    arche create interaction-select --parent <宿主> --name <name> \
      --display-name "状态下拉框" \
      --position <一句话作用> --label "状态" \
      --options-description "待启动 / 运行中 / 已完成" --required true

  更新：
    arche update <select> --options-description <选项> --multiple true

