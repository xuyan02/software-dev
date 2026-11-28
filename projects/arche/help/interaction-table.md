interaction-table

  定位：
    表格。用于展示多列结构化数据。

  字段：
    --column              列名和顺序；可重复，必填
    --data-description    数据来源和范围，必填
    --selection           none、single 或 multiple；不填默认 none
    --position            一句话说明表格让用户查看什么
    --note                特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际行数据、排序、分页；分页用 pagination 元素。
    - columns 写用户可见列名，不写数据库字段。

  创建：
    arche create interaction-table --parent <宿主> --name <name> \
      --position <一句话作用> --column 任务 --column 状态 --column 执行者 \
      --data-description "当前项目的任务。" --selection single

  更新：
    arche update <table> --selection multiple

