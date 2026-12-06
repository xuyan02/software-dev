interaction-slider

  定位：
    滑块。用于连续或有序数值选择。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label       字段标签，必填
    --min         数值下限，整数；省略时记 0（`min`/`max` 是整数，没有 null 态，
                   是公共省略规则的例外；创建时必须与 --max 一起写）
    --max         数值上限，整数；省略时记 0；创建时必须与 --min 一起写
    --step        数值步长，整数；省略时记录里是 `null`，不是 1；要固定步长必须写出
    --default     设计默认值，整数；省略时记录里是 `null`

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 离散选项用 select 或 radio-group。
    - 始终同时写 --min 与 --max，并自己保证 min <= max。

  创建：
    arche create interaction-slider --parent <宿主> --name <name> \
      --display-name "优先级滑块" \
      --position <一句话作用> --label "优先级" --min 0 --max 10 --step 1 \
      --default 5

  更新：
    arche update <slider> --default 7

