interaction-number-input

  定位：
    数字输入。

  字段：
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --default        固定设计默认值
    --min            数值下限
    --max            数值上限
    --step           数值步长；不填默认 1
    --validation     整数/小数规则和错误提示
    --position       一句话说明字段让用户填写什么
    --note           特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际数值或运行时计算结果；写清单位和合法范围。

  创建：
    arche create interaction-number-input --parent <宿主> --name <name> \
      --position <一句话作用> --label "重试次数" --min 0 --max 10 --step 1 \
      --default 3

  更新：
    arche update <number-input> --min 0 --max 20

