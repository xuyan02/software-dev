interaction-command

  定位：
    CLI 的一次性命令。根命令进入系统顶层；子命令挂在父命令下，完整调用由父链
    推导。命令可以同时有参数和子命令。

  字段：
    --parameter    位置参数或选项，JSON 对象；可重复
    --position     一句话说明命令做什么
    --note         特殊状态说明

  宿主：
    InteractionSystem（根命令）或父 command（子命令）。

  写法：
    - name 是本级命令词，例如 `issue`、`list`；不写完整路径。
    - 描述文字写完整调用，例如 `issue list`。
    - 子命令由创建子 command 自动维护，不手工写。
    - 不设 invocation、display_name、output、exit_codes、aliases、examples。

  --parameter 的 JSON 字段：
    name          参数名；位置参数写值名，选项写 `--force` 或 `-f, --force`
    kind          `argument` 或 `option`；不填默认 argument
    description   参数说明
    required      是否必填
    value_name    带值选项的值名；flag 省略
    default       只用于非必填参数
    multiple      是否可重复；不填默认 false

  创建：
    arche create interaction-command --parent interaction/system/<system> \
      --name issue --position "管理问题。"

    arche create interaction-command \
      --parent interaction/system/<system>/command/issue \
      --name list --position "列出问题。" \
      --parameter '{"name":"--status","kind":"option","description":"只列出指定状态。","required":false,"value_name":"status"}'

  更新：
    arche update <command> --parameter '<JSON>' --position <一句话作用>

