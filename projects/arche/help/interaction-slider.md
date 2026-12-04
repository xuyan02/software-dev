interaction-slider

  定位：
    滑块。用于连续或有序数值选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label       字段标签，必填
    --min         数值下限，必填（但记录里是 `i64`，省略时静默写成 0，
                   `arche check interaction` 无法区分「没填」和「真的 0」）
    --max         数值上限，必填（同上，省略时是 0；min 与 max 的关系也不校验）
    --step        数值步长；省略表示「未确定」（记录里是 null，没有默认 1）
    --default     设计默认值，整数
    --position    一句话说明滑块让用户调整什么，必填（`arche check interaction` 要求非空）
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 离散选项用 select 或 radio-group。

  创建：
    arche create interaction-slider --parent <宿主> --name <name> \
      --display-name "优先级滑块" \
      --position <一句话作用> --label "优先级" --min 0 --max 10 --step 1 \
      --default 5

  更新：
    arche update <slider> --default 7

