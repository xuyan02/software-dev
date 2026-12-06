interaction-pagination

  定位：
    分页控件。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --page-size   每页条数，必填

  宿主：
    page 或 panel（设计约定：检查器只拦 menu/notification/tooltip 的宿主，普通元素的
    宿主种类要自己确认）。作为 table 或 list 的兄弟元素，放在它们之后：children 的
    顺序就是界面上的顺序。

  写法：
    - 不写当前页、总页数、实际页码；这些是运行时数据。

  创建：
    arche create interaction-pagination --parent <宿主> --name <name> \
      --display-name "任务分页器" \
      --position <一句话作用> --page-size 20

  更新：
    arche update <pagination> --page-size 50

