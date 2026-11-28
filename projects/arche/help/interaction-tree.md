interaction-tree

  定位：
    树。用于展示层级数据。

  字段：
    --data-description    树的数据范围，必填
    --node-description    每个节点显示什么，必填
    --selection           none、single 或 multiple；不填默认 none
    --position            一句话说明树让用户查看什么
    --note                特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际树数据；无层级的列表用 list。

  创建：
    arche create interaction-tree --parent <宿主> --name <name> \
      --position <一句话作用> \
      --data-description "项目需求的层级结构。" \
      --node-description "每个节点显示需求名称和类型。"

  更新：
    arche update <tree> --selection single

