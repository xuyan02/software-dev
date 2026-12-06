interaction-select

  定位：
    下拉单选或多选。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label                 字段标签，必填
    --options-description   固定选项或数据来源，必填
    --multiple              是否多选；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--multiple false`
    --required              是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --default               固定设计默认值
    --placeholder           空值提示，可选

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - `--options-description` 写固定选项或数据来源；不写实际选项值。

  创建：
    arche create interaction-select --parent <宿主> --name <name> \
      --display-name "状态下拉框" \
      --position <一句话作用> --label "状态" \
      --options-description "待启动 / 运行中 / 已完成" --required true

  更新：
    arche update <select> --options-description <选项> --multiple true

