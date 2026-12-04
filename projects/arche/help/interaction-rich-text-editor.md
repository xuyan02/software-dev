interaction-rich-text-editor

  定位：
    富文本编辑。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --placeholder    空值提示，可选
    --required       是否必填；不填默认 false
    --toolbar        允许的格式能力；可重复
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
    arche update <rich-text-editor> --toolbar bold --toolbar link

