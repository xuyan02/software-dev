interaction-pagination

  定位：
    分页控件。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --page-size   每页条数，必填

  宿主：
    page 或 panel（这是设计约定，不是检查项：`arche create` 和 `arche check interaction`
    都不按种类限制普通元素的宿主，pagination 挂在 menu、dialog 或 tooltip 下也会被接受；
    放之前自己确认宿主种类）。通常放在 table 或 list 附近。

  写法：
    - 不写当前页、总页数、实际页码；这些是运行时数据。

  创建：
    arche create interaction-pagination --parent <宿主> --name <name> \
      --display-name "任务分页器" \
      --position <一句话作用> --page-size 20

  更新：
    arche update <pagination> --page-size 50

