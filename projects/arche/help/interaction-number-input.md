interaction-number-input

  定位：
    数字输入。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --default        固定设计默认值
    --min            整数下限
    --max            整数上限
    --step           整数步长；省略表示「未确定」（记录里是 null，实现方自己决定步长）
    --validation     输入规则和错误提示（只描述，不改变字段类型）

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际数值或运行时计算结果；写清单位和合法范围。
    - `--min`、`--max`、`--step` 只接受整数，记录里也没有小数上下限；需要小数范围
      （金额、比例）时改用 text-input，并在 `--validation` 里描述规则。
    - 始终同时写 --min 与 --max，并自己保证 min <= max、step > 0、default 落在区间内
      且是数字。

  创建：
    arche create interaction-number-input --parent <宿主> --name <name> \
      --display-name "重试次数输入框" \
      --position <一句话作用> --label "重试次数" --min 0 --max 10 --step 1 \
      --default 3

  更新：
    arche update <number-input> --min 0 --max 20

