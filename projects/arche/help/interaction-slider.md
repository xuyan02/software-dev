interaction-slider

  定位：
    滑块。用于连续或有序数值选择。

  字段：
    --label       字段标签，必填
    --min         数值下限，必填
    --max         数值上限，必填
    --step        数值步长；不填默认 1
    --default     设计默认值，整数
    --position    一句话说明滑块让用户调整什么
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 离散选项用 select 或 radio-group。

  创建：
    arche create interaction-slider --parent <宿主> --name <name> \
      --position <一句话作用> --label "优先级" --min 0 --max 10 --step 1 \
      --default 5

  更新：
    arche update <slider> --default 7

