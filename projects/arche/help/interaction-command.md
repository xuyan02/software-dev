interaction-command

  定位：
    CLI 的一次性命令。根命令进入系统顶层；子命令挂在父命令下，完整调用由父链
    推导。命令可以同时有参数和子命令。

  字段：
    公共字段 --name / --parent / --position / --note / --display-name 与公共写法见 `arche help interaction`。
    --parameter    位置参数或选项，JSON 对象；可重复

  宿主：
    InteractionSystem（根命令）或父 command（子命令）。根命令是系统 top_level 成员，
    所以该系统必须是 medium = cli：medium = ui 的系统只允许 page/dialog 进 top_level，
    在里面建根 command 会先在创建时成功、再被 `arche check interaction` 判为
    「command does not match medium」。先 `arche show interaction/system/<system>` 确认
    medium 再建。

  写法：
    - name 是本级命令词，例如 `issue`、`list`；不写完整路径。
    - 描述文字写完整调用，例如 `issue list`。
    - 子命令列表（properties 里的 subcommands）由创建子 command 时自动追加，不手工写；
      它是 qname 字符串数组、不是对象引用：删除子命令不会清理它，`arche check interaction`
      也不校验其存在性与父链，所以删过子命令后要重写父命令的该列表（或重建父命令），
      否则 `arche show` 会打印一个已不存在的子命令。
    - 不设 invocation、output、exit_codes、aliases、examples。

  --parameter 的 JSON 字段：
    name          参数名；位置参数写值名，选项写 `--force` 或 `-f, --force`
    kind          `argument` 或 `option`；省略时记为 `argument`
    description   参数说明
    required      是否必填；省略时记为 false（这个字段是非 Option 的 bool）
    value_name    带值选项的值名；flag 省略
    default       只用于非必填参数
    multiple      是否可重复；省略时记录里是 `null`，不是 false；要表达不可重复必须写
                  `"multiple": false`

  创建：
    arche create interaction-command --parent interaction/system/<system> \
      --name issue --display-name "问题命令" --position "管理问题。"

    arche create interaction-command \
      --parent interaction/system/<system>/command/issue \
      --name list --display-name "问题列表命令" --position "列出问题。" \
      --parameter '{"name":"--status","kind":"option","description":"只列出指定状态。","required":false,"value_name":"status"}'

  更新：
    arche update <command> --parameter '<JSON>' --position <一句话作用>

    --parameter 是整表替换，不是追加：更新时只给一个参数会删掉命令已有的其余参数，
    `arche check interaction` 不校验 parameters，不会报出这件事。要保留的参数必须一起给出。

