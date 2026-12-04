interaction-number-input

  定位：
    数字输入。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --default        固定设计默认值
    --min            数值下限
    --max            数值上限
    --step           数值步长；不填默认 1
    --validation     整数/小数规则和错误提示
    --position       一句话说明字段让用户填写什么，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际数值或运行时计算结果；写清单位和合法范围。

  创建：
    arche create interaction-number-input --parent <宿主> --name <name> \
      --display-name "重试次数输入框" \
      --position <一句话作用> --label "重试次数" --min 0 --max 10 --step 1 \
      --default 3

  更新：
    arche update <number-input> --min 0 --max 20

