interaction-tree

  定位：
    树。用于展示层级数据。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --data-description    树的数据范围，必填
    --node-description    每个节点显示什么，必填
    --selection           none、single 或 multiple；省略时记录里是 `null`（没有消费者把 null 当 none），不可选中时要显式写 --selection none
    --position            一句话说明树让用户查看什么，必填（`arche check interaction` 要求非空）
    --note                特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际树数据；无层级的列表用 list。

  创建：
    arche create interaction-tree --parent <宿主> --name <name> \
      --display-name "需求树" \
      --position <一句话作用> \
      --data-description "项目需求的层级结构。" \
      --node-description "每个节点显示需求名称和类型。"

  更新：
    arche update <tree> --selection single

