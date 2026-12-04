interaction-number-input

  定位：
    数字输入。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --default        固定设计默认值
    --min            数值下限
    --max            数值上限
    --step           数值步长；省略表示「未确定」（记录里是 null，实现方自己决定步长）
    --validation     整数/小数规则和错误提示

    `arche check interaction` 只校验必填字段与结构，不校验取值：--min/--max/--step/--default/
    --validation 只被原样写进 properties，倒置区间（`--min 10 --max 0`）、`--step 0`、非数字
    默认值都会被静默接受。写的时候自己保证 min <= max、step > 0、default 落在区间内且是数字。
    检查范围见 `arche help interaction` 的「检查范围」。

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 不写实际数值或运行时计算结果；写清单位和合法范围。

  创建：
    arche create interaction-number-input --parent <宿主> --name <name> \
      --display-name "重试次数输入框" \
      --position <一句话作用> --label "重试次数" --min 0 --max 10 --step 1 \
      --default 3

  更新：
    arche update <number-input> --min 0 --max 20

