interaction-tree

  定位：
    树。用于展示层级数据。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --data-description    树的数据范围，必填
    --node-description    每个节点显示什么，必填
    --selection           none、single 或 multiple；省略时记录里是 `null`，不是 none；
                          要表达不可选中必须写 `--selection none`

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际树数据；无层级的列表用 list。

  创建：
    arche create interaction-tree --parent <宿主> --name <name> \
      --display-name "需求树" \
      --position <一句话作用> \
      --data-description "项目需求的层级结构。" \
      --node-description "每个节点显示需求名称和类型。"

  更新：
    arche update <tree> --selection single

