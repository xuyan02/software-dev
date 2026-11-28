interaction-code-editor

  定位：
    代码编辑。

  字段：
    --label          字段标签，必填
    --language       设计已知的语言，例如 rust、typescript；未知时省略
    --required       是否必填；不填默认 false
    --validation     语法或长度限制
    --position       一句话说明编辑什么代码
    --note           特殊状态说明

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际代码；普通短文本用 textarea。

  创建：
    arche create interaction-code-editor --parent <宿主> --name <name> \
      --position <一句话作用> --label "脚本" --language bash --required true

  更新：
    arche update <code-editor> --language rust

