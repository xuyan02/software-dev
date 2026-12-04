interaction-list

  定位：
    列表。用于展示一组同类条目。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --data-description    列表数据，必填
    --item-description    每一项显示什么，必填
    --selection           none、single 或 multiple；省略时记录里是 `null`（没有消费者把 null 当 none）
    --position            一句话说明列表让用户查看什么，必填（`arche check interaction` 要求非空）
    --note                特殊状态说明

  宿主：
    page、panel 或 dialog（这是设计约定，不是检查项：`arche create` 和
    `arche check interaction` 都不按种类限制普通元素的宿主，list 挂在 tooltip、button 挂在
    command 下都会被接受；后者还会被记进 command 的 subcommands。放之前自己确认宿主种类）。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际条目；多列结构化数据用 table。

  创建：
    arche create interaction-list --parent <宿主> --name <name> \
      --display-name "评论列表" \
      --position <一句话作用> \
      --data-description "当前任务的评论。" \
      --item-description "每条显示评论人、时间和正文。"

  更新：
    arche update <list> --selection single

