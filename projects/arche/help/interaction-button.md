interaction-button

  定位：
    触发动作的按钮。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --text       按钮上显示的文字，必填
    --position   一句话说明按钮让用户做什么，必填（`arche check interaction` 要求非空）
    --note       禁用、加载等特殊状态说明

  宿主：
    page、panel、dialog、menu 或 notification。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 按钮的作用写在 position；点击后的结果写在 Flow。
    - 不设 action、target、operation、style、icon。

  创建：
    arche create interaction-button --parent <宿主> --name <name> \
      --display-name "保存草稿按钮" \
      --position <一句话作用> --text "保存草稿"

  更新：
    arche update <button> --text "保存草稿" [--position <一句话作用>]

