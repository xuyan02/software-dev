interaction-switch

  定位：
    开关。用于立即生效的开/关设置。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label       开关名称，必填
    --default     true 或 false；设计默认值
    --position    一句话说明开关控制什么，必填（`arche check interaction` 要求非空）
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 需要提交的表单用 checkbox；多选用 checkbox。
    - 不用于不可逆操作。

  创建：
    arche create interaction-switch --parent <宿主> --name <name> \
      --display-name "自动重试开关" \
      --position <一句话作用> --label "启用自动重试" --default false

  更新：
    arche update <switch> --default true

