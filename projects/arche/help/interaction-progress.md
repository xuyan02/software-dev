interaction-progress

  定位：
    进度展示。

  字段：
    --value-description   进度值的含义和范围，必填
    --label               可选，说明进度代表什么
    --position            一句话说明进度的作用
    --note                特殊状态说明

  宿主：
    page、panel、dialog 或 notification。

  写法：
    - 不写实际百分比、颜色、动画。

  创建：
    arche create interaction-progress --parent <宿主> --name <name> \
      --position <一句话作用> --value-description "已完成任务数 / 总任务数，范围 0-100%。"

  更新：
    arche update <progress> --value-description <含义和范围> [--label <标题>]

