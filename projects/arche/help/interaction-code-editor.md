interaction-code-editor

  定位：
    代码编辑。

  字段：
    --display-name   控件名称，必填；格式：业务限定+控件类型
    --label          字段标签，必填
    --language       设计已知的语言，例如 rust、typescript；未知时省略
    --required       是否必填；不填默认 false
    --validation     语法或长度限制
    --position       一句话说明编辑什么代码，必填（`arche check interaction` 要求非空）
    --note           特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - display_name 写控件名称（业务限定 + 控件类型），不能用控件文案代替。
    - 不写实际代码；普通短文本用 textarea。

  创建：
    arche create interaction-code-editor --parent <宿主> --name <name> \
      --display-name "脚本代码编辑器" \
      --position <一句话作用> --label "脚本" --language bash --required true

  更新：
    arche update <code-editor> --language rust

