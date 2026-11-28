interaction-pagination

  定位：
    分页控件。

  字段：
    --page-size   每页条数，必填
    --position    一句话说明分页的作用
    --note        特殊状态说明

  宿主：
    page 或 panel，通常放在 table 或 list 附近。

  写法：
    - 不写当前页、总页数、实际页码；这些是运行时数据。

  创建：
    arche create interaction-pagination --parent <宿主> --name <name> \
      --position <一句话作用> --page-size 20

  更新：
    arche update <pagination> --page-size 50

