远程：

  arche remote add <url>
  arche remote show
  arche clone <url> <dir>
  arche clone <url> <dir> --branch <name>
  arche clone <url> <dir> --source <git-url>   # 覆盖远程记录的源码地址
  clone 自动继承远程仓库记录的 source 地址；一般不需要 --source。
  不带 --branch 时 clone 建在远端的 main 上（远端没有 main 时用其分支清单里的第一个名字，
  所以分支名不叫 main 的远端仍可 clone）；本地路径远端读的是它自己的 HEAD。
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
  arche serve --stdio --root <repo>            # 普通会话：受保护分支只读
  arche serve --stdio --root <repo> --admin    # 管理员会话，由 forced command 决定

push：

  - 只推送当前分支，工作区里其他本地分支不会一起推送；
  - 记录先进入 incoming/ quarantine；
  - ref 使用 expected-old CAS；
  - push 成功后把 `refs/remotes/origin/<branch>` 写成这次发布的 tip：这条 ref 正是下一次
    push 的 expected，所以同一工作区连续 push（中间没有 fetch/pull）不会被自己上一次 push
    留下的旧值判成「远端分支变了」；分支已经落地、评论上传失败时也一样，重试能继续。这次
    写入与「传输把 ref 清单落到这些 ref 上」在同一把锁（`.arche/remotes.lock`）里完成，
    否则并发的 fetch/pull 会用旧清单把它覆盖回 push 之前的值、或把这条 ref 当成远端没有
    的分支删掉；
  - 非 force 要求 fast-forward；
  - 「远端这个分支在哪个提交」用 `arche branch list --remote` 回答（每行 `<分支>\t<提交>`，
    与本地分支清单是同一次读取）：这是 `refs/remotes/origin/*` 唯一对外的读法，调用方不需要
    知道 ref 落在 `.arche` 的哪个路径下，`cat` 失败也不会被当成「远端没有这个分支」；

  - 服务端支持多 ref 的 refs.transaction；
  - 受保护分支只能由管理员更新：HTTP 带 admin token（`--admin-token`），SSH 会话由启动它的
    forced command 决定（`--admin`）；两者是同一处判定（服务端提交一次 push 的那一步），
    普通客户端在两条传输上得到同一句拒绝——SSH 上不再有绕过保护的通道；
  - bundle 只带这次发布的提交可达的 commit/object 加上全部符号，按名字逐条读取（loose 或
    pack 内的记录同一个名字），所以一次 push 的代价是它带的差量，不是仓库的大小。

serve：

  - `--protect <branch>`（默认 `main`）给的就是整个受保护集合，重复给出表示「这几个分支」，
    不是追加到默认值上：`--protect release` 保护 `release` 而不再保护 `main`。生效的集合在启动时
    写出来（HTTP 是 `arche listening on ...` 那一行的 `protected branches:` 部分，stdio 每条会话
    在 stderr 上写一行身份与集合同样内容），值不是合法分支名时启动即报错。它在 HTTP 和 stdio
    上都生效；stdio 的受保护分支判定需要身份，而 stdio 会话没有请求头可以带 token，所以
    `--token` / `--admin-token` 与 `--stdio` 一起用会被拒绝，`--admin` 只属于 stdio；
  - `max_connections`（默认 128）：同时在服务的连接数上限，超出的连接回 `503` 并关闭；它没有
    「0 表示不限制」这一档，0 会让服务端照常启动却把每个连接都回 `503 too many connections`，
    所以启动时就报错（和两个 0 超时同一条规则）；
  - `io_timeout`（默认 60s）：单次读写的超时，按操作而不是按请求计，停住的对端交还线程；
  - 一次请求最多占多久也是一个数（`request_timeout`，默认 600s，从请求的第一个字节算起）：
    头和 body、以及给它的应答都在这个期限里，读和写每走一块都只等到「还剩多少」。没有这条界，
    一个在每个窗口里发（或读走）一个字节的对端就能无限期占住线程和连接槽——连接数的上限只管
    同时多少条，不管多久。请求自己的时间用完时，写「你的请求超时了」那条 `400` 会拿到一个
    `io_timeout` 窗口，客户端因此还能知道自己为什么被断开；
  - 这两个超时都没有「0 表示不限制」：0 等待在 socket 上是被拒绝的参数，0 时限的请求永远超时，
    所以启动时就报错（配置的值不能生效时不接受，而不是让每个请求失败）。被信号打断的读写会重试，
    不会把一个正在传输的应答截断在一半；
  - `accept` 失败只记日志并退避重试，不结束监听循环；
  - token 在读完请求头之后、读 body 之前判定：未认证的请求不会先让服务端持有它声明大小的
    body；
  - body 上限按请求分级：整包 push 128 MiB、单条记录 32 MiB、一份评论表 64 MiB（stdio 的
    `BUNDLE` / `PUT` / `COMMENTS` 用同一组数）；进程实际持有的 body 另有总量上限，超出的请求
    回 `503`，而不是让几个连接把进程内存吃光；
  - 记录清单四个入口（HTTP `GET /files`、stdio `PAGELIST`、`LIST`、`LIST <branch>`）是同一份实现：
    同一个上限、同一个「分支不存在」的答案。整份清单只为不认识分页的老客户端留着，放不进一个
    应答的上限时回 `413`（stdio 是 `ERR`），让对端按页取；
  - 仓库名在两处是同一个名字：`POST /repos?name=` 写下的名字，请求路径 `/<repo>/...` 里按同一
    规则解码后再判（空格、`?`、`#`、非 ASCII 在路径里是 `%20`、`%3F`、`%23` 和它的 UTF-8 字节），
    所以 `name=a b` 创建的仓库用 `/a%20b/...` 访问，而不是被截成 `/a` 的另一个仓库；编码不合法
    的路径段回 `400`；
  - `POST /repos` 创建的名字已经被占用时回 `409 Conflict`（已经有仓库、另一个初始化正在填这个
    目录、或 `.arche` 不是目录）：这是请求层的答案，一个丢了应答的重试或两个客户端同时建同一个
    名字据此能看出「名字被占，那个仓库已经在那儿」，而不是拿到一个分不清「忙」与「坏」的 `500`；
    目录或骨架写不出来才是 `500`；
  - 三个「此刻忙」的 `503`（连接槽满、进程 body 预算满、push 会话表满）都是请求被服务之前给的
    答案，所以客户端会把同一个请求原样再发几次（`arche-client` 的 HTTP 传输：最多 5 次，间隔
    200 ms 起每次加倍，约 3 秒）。重试用尽时报的是「服务端忙」并带着服务端自己的那句话，提示
    把命令再跑一次，而不是一个只能读成故障的状态码。会话表登记的是跨请求还占着区域的会话，所以
    这张表满只拒 `POST /push-session`；整包 push（`POST /push`）用一次自己发布并放弃的临时会话，
    不进这张表，也不会因为表满被拒；
  - `GET /repos` 只列出能读的仓库目录：名字不是一个路径段的不列，名字不能无损转成 UTF-8 的不列
    （路径段解码到 UTF-8，这种名字没有任何请求能拼出来，把字节替换成 U+FFFD 只会列出一个取不到的
    名字），被终止的 `arche init` / `arche clone` 留下的未完成初始化（`.arche` 里还有 `init.lock`）
    也不列——对它的每个请求都是 `Repository::open` 的那句错误，列出来等于给客户端一个用不了的仓库。

pull：

  - `arche pull` 只做 fast-forward；本地和远程分叉时直接报错；
  - `arche pull --rebase` 在分叉时以远程提交为父，把本地快照重放到远程之上；
  - `arche pull --rebase --onto <branch>` 换成重放到**另一个分支**的远程 tip 上（仍走同一套
    三方合并）：合并是 fast-forward，需要目标分支是源分支的祖先，任务分支落后于
    `arche_branch` 时只有这一步能让下一次合并仍然是快进，而不是每轮都以同一个分叉进入
    冲突解决；
  - 同一个 qname 两边都改了不同内容时报告冲突，不猜测合并结果；
  - `Root` 的字段分别指向技术、需求、概念、交互空间，可以按字段合并；
  - 评论只在 `updated_at` 上判新旧：两边都有的评论取后写入的那份，所以尚未 push 的
    resolve/clear 不会被 fetch/pull 换回旧状态，别的 workspace 已经写下的 resolve/clear 也会
    随 fetch/pull 进来；`resolved` 是单向的（不能被更旧的副本撤销），`deleted` 则和后写入的
    那份一致：`arche comment restore` 写一份更新的状态，可以撤销一次误 `clear`——被清空的
    评论以 tombstone 的形式保留，`arche comment list --cleared` 列出它（连同清空它的那个
    智能体），restore 需要的 id 就来自那里，别的 workspace 清空、经 fetch/pull 合并进来的评论
    也一样；
  - 时间戳来自另一端，超前本地时钟超过 5 分钟的值按 5 分钟计，所以写坏时钟或手拼载荷的副本
    不能凭一个不可能的时间戳永久赢过后续写入；夹的是决定合并新旧的那个 `updated_at`，
    `created_at` 不按读到的时刻夹——它是评论 identity 的一部分（`branch` + `target` + 正文 +
    作者 + `created_at`），按读到的时刻改写它会让同一份内容每次读出来都是另一条评论，合并
    于是不断把同一条评论复制一份；`created_at` 也不能当下界：它超过 5 分钟天花板时若仍用来
    floor `updated_at`，每次读取都会把这个字段抬到天花板，别的副本后写的结论 / clear / restore
    就永远赢不了合并；每条记录还带 `updated_by`，合并结果可以归因到写下那份状态的智能体；
  - 合并结果与本地相同就不写本地评论存储（不取写锁、不落盘），只读检出上的 fetch 也能导入
    一份没有变化的评论表；
  - rebase 成功后本地分支提交直接快进远程，随后可以 `arche push`。

放弃本地改动：

  arche pull --discard

  - 先取当前分支，然后把当前分支直接指向 origin/<branch>；
  - 丢弃本地分支提交、index 和 worktree 的改动；
  - 用于准备阶段：pull 失败时强制回到远程状态；
  - 远端已经删掉当前分支（Foundry 每次合并后都会删）时没有可回到的远程状态：
    命令失败并说明是哪个分支（退出码非 0），本地分支、index 和 worktree 保持不变；
    需要用远端状态时按「远端没有这个分支」重新创建，再 `arche push`。
  - 退出码只表示一件事：工作区已经在远端。什么都没做的「成功」会把一份 pull
    不下来的工作区当成已同步，所以这种情况一律报错。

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

  push、clone、fetch 成功后自动把新到的 loose records 发布成一个独立的 pack；
  已有 pack 不会被重写，所以一次 push 的写代价是它带的差量，不是仓库规模；
  新 pack 写在仓库已有的格式里（已有 pack 全是 v1 时写 v1），所以为老服务端准备好的
  仓库不会被下一次传输换成 v2；
  本地路径远端也是这个规则：记录树逐棵复制，但带来的 pack 走与到达的 pack 相同的发布路径，
  写进接收仓库已有的格式，而不是按字节复制（否则一次 push 就能让准备好的仓库多出一个
  它服务的对端读不了的 pack，而 push 照常报成功）；
  一个仓库最多保留 32 个 pack，超过时合并成一个（去重后删除旧 pack，格式沿用已有 pack）；
  `arche repack` 主动把 loose records 和所有 pack 合并成一个（减少 inode；已经只有一个
  pack 且没有 loose records 时不重写）；
  `arche repack --legacy` 写出旧版 v1 pack，供无法读取 v2 的服务端使用。
  格式只由这两条命令改变。

fetch：

  pull 只请求当前分支的 commit、snapshot 对象和符号；
  服务端不再列出 pack 文件，pack 内对象通过虚拟 loose 路径按需读取；
  本地已存在 loose 或 packed record 时跳过下载；
  当前分支提交和全部 snapshot 对象已在本地时，pull 跳过记录传输和 repack。
  记录清单按页返回，对端按记录集的版本缓存一次计算：每页是同一份清单的切片，
  记录增删（含 repack 发布新 pack、gc 回收）都会让版本前进，所以缓存清单不会漏掉
  新增的名字、也不会继续列出已被回收的名字。分支清单的依据是该分支 tip：
  分支在传输过程中被别的客户端 `arche push --force` 改写到另一条历史时，旧游标
  之后的页来自另一份清单，这次分支清单作废、按新 tip 重取（上限 `MAX_RELISTS`，
  用尽后不再失败，而是不指向任何 ref 并正常结束）。
  全量清单的依据是记录树、不是 ref，所以它不重取：任何一个分支在传输过程中出现
  或被快进都不会让清单少掉名字，只有 gc 会删掉名字。`refs/remotes/origin/<branch>`
  只在这个分支的 tip 就是本次清单所依据的 ref 清单给它列的那个 tip、且带齐了清单
  给出的每个名字时才移动；没被移动的分支报给调用方（`FetchTransfer::stale`），
  本次传输读到的整份 ref 清单也一并给出（`FetchTransfer::refs`）。
  上面这条规则只有一份实现，HTTP、SSH 和本地目录远端都走它：本地远端逐棵树复制记录，
  所以清单与记录天然对得上，但逐树复制不是原子的，中途被杀会留下一条指向读不出来的提交的
  分支——它同样不被指向、同样进 `stale`，而不是先记成远端 tip、等 `pull` / `checkout`
  读提交时才失败。
  拿这条 ref 做决定的命令会先把 ref 补齐：补到「最后一次读到的 ref 清单」所给的
  tip 上，判断依据是这份清单与磁盘上的 ref 逐分支比对，每次补齐后再按最新清单比对
  一次。只比「上一次传输报的没带回来的分支」不够——按分支取的传输只移动它自己的
  ref，清单里其余分支既不被指向也不被报告；补齐期间别的新建分支又不在任何一次传输
  的列表里。两者都会被后续命令当成「远端没有这个分支」或「远端就是那条旧 ref」。
  补齐按分支取清单（上限 `MAX_RELISTS`，仍然对不上就报错并点名这些分支）；
  `arche fetch` 与 `clone` 补全部，`pull` / `pull --discard` 只补自己读的那一个分支，
  取不到就报错而不是按旧值决定。`clone` 之所以也要补全部：新目录里「没有这条 ref」
  与「远端没有这个分支」分不开，`arche checkout` 会把远端确实有的分支说成不存在，
  而 clone 已经结束，没有别的传输会纠正它。
  远端不再列出的分支，其 `refs/remotes/origin/<branch>` 会被删掉；「读这一份
  ref 清单」和「按它写这些 ref」是一步（`.arche/remotes.lock`），所以并发传输
  不会用一份旧清单删掉另一个传输刚按新清单写下的分支 ref。push 写自己发布的 tip
  也在这把锁里，原因相同（见上面的 push 一节）。
  对端若没有按分支的清单（更老的版本，只会回全量清单），它就没有「某个分支」的
  答案，补的是全量清单再走一遍（一次回答所有留在原处的分支，同样按 `MAX_RELISTS`
  计）；`fetch` 与 `pull` / `pull --discard` 在这一支上走同一条路。走完仍然对不上
  就报错，而不是留下一条会被当成远端的旧 ref。上限按分支计，不按对端的分支集合
  计：补齐期间别处新建的分支是下一次比对要补的分支，不会被记成这次补齐的失败。
  一次补齐整体还有预算（`MAX_COMPLETION_GROWTH`）：首份 ref 清单给出的分支，
  加上补齐期间新出现的分支的一个固定余量（每次补齐都是一次完整传输）。远端若每
  回答一次就多命名一个新分支，预算用尽时整次传输报错并点名仍未补齐的分支，而不是
  让 `fetch` / `clone` 永不返回。
