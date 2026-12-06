interaction-switch

  定位：
    开关。用于立即生效的开/关设置。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label       开关旁的文字，必填
    --default     true 或 false；设计默认值

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - 随表单一起提交的布尔项用 checkbox；多个互斥选项用 radio-group。
    - 不用于不可逆操作。

  创建：
    arche create interaction-switch --parent <宿主> --name <name> \
      --display-name "自动重试开关" \
      --position <一句话作用> --label "启用自动重试" --default false

  更新：
    arche update <switch> --default true

