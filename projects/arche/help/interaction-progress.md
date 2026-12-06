interaction-progress

  定位：
    进度展示。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --value-description   进度值的含义和范围，必填
    --label               进度条旁的标签文字，可选

  宿主：
    page、panel、dialog 或 notification。

  写法：
    - 不写实际百分比、颜色、动画。

  创建：
    arche create interaction-progress --parent <宿主> --name <name> \
      --display-name "任务完成进度条" \
      --position <一句话作用> --value-description "已完成任务数 / 总任务数，范围 0-100%。"

  更新：
    arche update <progress> --value-description <含义和范围> [--label <标签>]

