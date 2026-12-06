interaction-code-editor

  定位：
    代码编辑。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --label          字段标签，必填
    --language       设计已知的语言，例如 rust、typescript；未知时省略
    --required       是否必填；省略时记录里是 `null`，不是 false；要表达 false 必须写 `--required false`
    --validation     语法或长度限制

  宿主：
    page、panel 或 dialog。

  写法：
    - 不写实际代码；短文本用 text-input，长说明用 textarea。

  创建：
    arche create interaction-code-editor --parent <宿主> --name <name> \
      --display-name "脚本代码编辑器" \
      --position <一句话作用> --label "脚本" --language bash --required true

  更新：
    arche update <code-editor> --language rust

