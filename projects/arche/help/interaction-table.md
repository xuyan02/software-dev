interaction-table

  定位：
    表格。用于展示多列结构化数据。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --column              列名和顺序；可重复，必填；更新时整表替换（不是追加），要保留的列必须一起给出
    --data-description    数据来源和范围，必填
    --selection           none、single 或 multiple；省略时记录里是 `null`（没有消费者把 null 当 none）
    --position            一句话说明表格让用户查看什么，必填（`arche check interaction` 要求非空）
    --note                特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际行数据、排序、分页；分页用 pagination 元素。
    - columns 写用户可见列名，不写数据库字段。

  创建：
    arche create interaction-table --parent <宿主> --name <name> \
      --display-name "任务表格" \
      --position <一句话作用> --column 任务 --column 状态 --column 执行者 \
      --data-description "当前项目的任务。" --selection single

  更新：
    # --column 是整表替换：改列必须一次写全，否则未列出的列会消失。
    arche update <table> --column 任务 --column 状态 --column 执行者 --column 优先级
    arche update <table> --selection multiple

