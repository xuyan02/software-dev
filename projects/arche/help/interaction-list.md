interaction-list

  定位：
    列表。用于展示一组同类条目。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --data-description    列表数据，必填
    --item-description    每一项显示什么，必填
    --selection           none、single 或 multiple；省略时记录里是 `null`，不是 none；
                          要表达不可选中必须写 `--selection none`

  宿主：
    page、panel 或 dialog（设计约定：检查器只拦 menu/notification/tooltip 的宿主，
    普通元素的宿主种类要自己确认）。

  写法：
    - 不写实际条目；多列结构化数据用 table。

  创建：
    arche create interaction-list --parent <宿主> --name <name> \
      --display-name "评论列表" \
      --position <一句话作用> \
      --data-description "当前任务的评论。" \
      --item-description "每条显示评论人、时间和正文。"

  更新：
    arche update <list> --selection single

