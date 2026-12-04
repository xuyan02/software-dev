interaction-rich-text-editor

  定位：
    富文本编辑。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；省略时记录里是 `null`（没有消费者把 null 当 false）
    --toolbar        允许的格式能力；可重复，更新时整表替换（不是追加），要保留的
                     能力必须一起给出
    --validation     长度或内容限制
    --position       一句话说明编辑什么内容，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - toolbar 写能力名，例如 bold、italic、link、list；不写具体按钮布局。
    - 不写 HTML。

  创建：
    arche create interaction-rich-text-editor --parent <宿主> --name <name> \
      --display-name "任务说明富文本编辑器" \
      --position <一句话作用> --label "任务说明" \
      --toolbar bold --toolbar italic --toolbar link --toolbar list

  更新：
    # --toolbar 是整表替换：这一条会把能力改成只有 bold 和 link，italic/list 消失。
    arche update <rich-text-editor> --toolbar bold --toolbar link
    # 要保留原有能力就必须一次写全：
    arche update <rich-text-editor> --toolbar bold --toolbar italic --toolbar link \
      --toolbar list

