interaction-chart

  定位：
    图表。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --chart-type          line、bar、pie、area 或 scatter，必填
    --data-description    展示什么数据，必填
    --axes-description    坐标轴含义；无坐标轴时省略

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际数据点、颜色、图例样式。

  创建：
    arche create interaction-chart --parent <宿主> --name <name> \
      --display-name "发布次数折线图" \
      --position <一句话作用> --chart-type line \
      --data-description "每周发布次数。" \
      --axes-description "横轴是周，纵轴是发布次数。"

  更新：
    arche update <chart> --chart-type bar --data-description <说明>

