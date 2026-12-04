interaction-checkbox

  定位：
    复选框。用于表单提交的布尔选择。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label       复选框文字，必填
    --default     true 或 false；设计默认值
    --required    是否必须勾选；不填默认 false
    --position    一句话说明勾选的含义，必填（`arche check interaction` 要求非空）
    --note        特殊状态说明

  宿主：
    page、panel、dialog 或 menu。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 多个互斥选项用 radio-group；立即生效的开关用 switch。

  创建：
    arche create interaction-checkbox --parent <宿主> --name <name> \
      --display-name "服务条款同意复选框" \
      --position <一句话作用> --label "我已阅读并同意服务条款" --required true

  更新：
    arche update <checkbox> --default false

