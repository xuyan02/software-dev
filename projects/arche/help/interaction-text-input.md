interaction-text-input

  定位：
    单行文本输入。

  字段：
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --default        设计决定的固定默认值
    --validation     长度、格式、范围或错误提示
    --position       一句话说明字段让用户填写什么
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际用户输入；不写正则表达式。
    - 数据相关默认值不写；只写设计决定的固定默认值。

  创建：
    arche create interaction-text-input --parent <宿主> --name <name> \
      --position <一句话作用> --label "任务名称" \
      --placeholder "请输入任务名称" --required true \
      --validation "长度为 1-80 个字符。"

  更新：
    arche update <text-input> --label <标签> --required true

