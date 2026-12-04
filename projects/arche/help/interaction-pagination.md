interaction-pagination

  定位：
    分页控件。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --page-size   每页条数，必填
    --position    一句话说明分页的作用，必填（`arche check interaction` 要求非空）
    --note        特殊状态说明

  宿主：
    page 或 panel，通常放在 table 或 list 附近。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写当前页、总页数、实际页码；这些是运行时数据。

  创建：
    arche create interaction-pagination --parent <宿主> --name <name> \
      --display-name "任务分页器" \
      --position <一句话作用> --page-size 20

  更新：
    arche update <pagination> --page-size 50

