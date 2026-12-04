interaction-progress

  定位：
    进度展示。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --value-description   进度值的含义和范围，必填
    --label               可选，说明进度代表什么
    --position            一句话说明进度的作用，必填（`arche check interaction` 要求非空）
    --note                特殊状态说明

  宿主：
    page、panel、dialog 或 notification。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际百分比、颜色、动画。

  创建：
    arche create interaction-progress --parent <宿主> --name <name> \
      --display-name "任务完成进度条" \
      --position <一句话作用> --value-description "已完成任务数 / 总任务数，范围 0-100%。"

  更新：
    arche update <progress> --value-description <含义和范围> [--label <标题>]

