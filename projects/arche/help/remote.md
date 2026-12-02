远程：

  arche remote add <url>
  arche remote show
  arche clone <url> <dir>
  arche clone <url> <dir> --branch <name>
  arche clone <url> <dir> --source <git-url>   # 覆盖远程记录的源码地址
  clone 自动继承远程仓库记录的 source 地址；一般不需要 --source。
  arche push
  arche push --force
  arche fetch
  arche pull
  arche pull --rebase
  arche pull --discard

本地路径：

  arche init --source <git-url>
  arche remote add /path/to/remote.arche

HTTP：

  arche remote add http://host:7700/<repo>
  arche serve --root <dir> --listen <addr> --token <token>

SSH：

  arche remote add ssh://foundry-arche@host/<repo>
  arche serve --stdio --root <repo>

push：

  - 只推送当前分支，工作区里其他本地分支不会一起推送；
  - 记录先进入 incoming/ quarantine；
  - ref 使用 expected-old CAS；
  - 非 force 要求 fast-forward；
  - 服务端支持多 ref 的 refs.transaction；
  - 受保护分支只能由 admin token 更新。

pull：

  - `arche pull` 只做 fast-forward；本地和远程分叉时直接报错；
  - `arche pull --rebase` 在分叉时以远程提交为父，把本地快照重放到远程之上；
  - 同一个 qname 两边都改了不同内容时报告冲突，不猜测合并结果；
  - `Root` 的字段分别指向技术、需求、概念、交互空间，可以按字段合并；
  - 更新评论时以本地评论为准：远端同名评论不会覆盖本地 resolved/cleared 状态；
  - rebase 成功后本地分支提交直接快进远程，随后可以 `arche push`。

放弃本地改动：

  arche pull --discard

  - 先 fetch，然后把当前分支直接指向 origin/<branch>；
  - 丢弃本地分支提交、index 和 worktree 的改动；
  - 用于准备阶段：pull 失败时强制回到远程状态；
  - 远端已经删掉当前分支（Foundry 每次合并后都会删）时没有可回到的远程状态：
    命令成功返回并提示是哪个分支，本地分支、index 和 worktree 保持不变，
    需要重新上远端时用 `arche push`。

手动 rebase：

  arche pull --rebase --manual

  - 分叉时把本地工作保存到分支 `rebase-backup/<branch>-<timestamp>`；
  - 当前分支和 worktree 直接重置到 `origin/<branch>`；
  - 不改远程；之后手工把本地改动重新写到当前 worktree；
  - 用 `arche diff --ref <backup>` 查看需要重做的对象；
  - 用 `arche show <qname> --ref <backup> --format json` 查看原内容；
  - 重新编辑后 `arche add -A`、`arche commit`、`arche push`。

冲突检查不需要 clone，直接读取已 fetch 的提交：

  arche show <qname> --ref origin/<branch> --format json
  arche show <qname> --ref <commit> --format md --recursive

`--ref` 可以是本地分支、`origin/<branch>` 或 commit hash；不修改工作区。

pack：

  push、clone、fetch 成功后自动 repack；
  自动 repack 会合并 loose records 和已有 pack，减少 inode；
  已经只有一个 indexed pack 且没有 loose records 时不重写；
  只有一个 indexed pack 时，新 loose records 会直接 append 到该 pack；
  `arche repack --legacy` 写出旧版 v1 pack，供无法读取 v2 的服务端使用。

fetch：

  pull 只请求当前分支的 commit、snapshot 对象和符号；
  服务端不再列出 pack 文件，pack 内对象通过虚拟 loose 路径按需读取；
  本地已存在 loose 或 packed record 时跳过下载；
  当前分支提交和全部 snapshot 对象已在本地时，pull 跳过记录传输和 repack。
  记录清单按页返回，每页都由对端按当时的 ref 现算，所以一次传输走完清单后
  复核一次 ref 清单（HTTP `GET /refs`，stdio `REFS`）：分支在传输过程中被别的
  客户端 `arche push --force` 改写到另一条历史时，旧游标之后的页来自另一份清单，
  这次清单作废、按新 ref 重取（上限 `MAX_RELISTS`，超出则传输失败）；
  `refs/remotes/origin/<branch>` 只在这份清单的依据未变、且带齐了它给出的每个
  名字时才移动。
