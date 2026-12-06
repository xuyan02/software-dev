# 跨工程约定

## 仓库与构建单元

- 整个 `software-dev` 是一个 git 仓库。
- 根 `Cargo.toml` 是唯一的 workspace 根；Rust crate 默认都是它的成员，只有一个根
  `Cargo.lock` 和一个根 `target/`。
- Cargo 不支持嵌套 workspace：不要在 `projects/<name>/` 下再放 `[workspace]`。唯一的例外是
  `docs/projects.md` 里登记为「独立 workspace」的工程（当前是
  `projects/foundry/capsules/android-capsule` 与 `projects/foundry/capsules/browser-capsule`）；
  它们必须列在 `scripts/check-all.sh` 的 `STANDALONE`
  里（CI 的 `check` 作业执行的就是这个脚本，没有第二份清单），否则它们的测试、lint 与
  `cargo deny check` 不会在任何门禁里执行。其它工程（含 `data-core`、`template-core`）一律是
  根 workspace 成员。

## 目录

- `projects/<name>/`：一个工程的代码、文档、部署和迁移。
  - `crates/`：库 crate（domain、app、adapters、api-*、web、cli）。
  - `services/`：可执行服务，作为组合根。
  - `xtask/`：工程任务。
- `shared/`：跨工程共享的模板、schema、协议定义。不要放业务代码。
- `scripts/`：容器级脚本。
- 本地 Postgres 只有一处定义：`projects/foundry/deploy/compose/docker-compose.yml`（全栈入口，其中定义
  `postgres`）。只起数据库用
  `docker compose -f projects/foundry/deploy/compose/docker-compose.yml up -d postgres`；不要另建一份
  定义，两份定义会争同一个 5432 端口，数据卷却互不相通。

## Rust 工程

- 共享依赖版本写在根 `[workspace.dependencies]`，成员 crate 用 `.workspace = true`。
- 根 `rust-toolchain.toml` 固定工具链；`rustfmt.toml`、`clippy.toml`、`deny.toml`（cargo-deny 的 `licenses` / `advisories` / `multiple-versions` 策略）、`deny-layers.toml`（各层依赖方向）也在根目录。
- 采用六边形架构，各层依赖规则如下：
  - `domain` 是最内层，不依赖 workspace 内其它任何成员（别的层或共享库）；按 ADR 0001 的 2026-11-29 修订，它可以按需使用 I/O、async 运行时或 Web 框架。
  - `app` 定义用例和端口，只依赖 `domain`。
  - `adapters` 实现端口。
  - `api-*` 是入站适配器。
- 依赖方向的强制来源按层而论：`deny-layers.toml` 目前只逐层声明 `foundry-domain`、`foundry-app`、`arche-core` 三层，`scripts/check-deny-coverage.sh` 只把这三层的声明与它从各成员 manifest 读出的 workspace 内依赖图作比对（缺项、多余的条目、层点名自己都失败），因此改这三层的可见集合必须显式改这份声明，否则门禁变红、diff 里会带上策略改动。`adapters` / `api-*` / `web` / `cli` / `services` 没有声明条目，改它们的依赖方向不会让门禁变红，只由评审把关。无论哪一层，方向本身是否合规都由评审判定，不是门禁的一步（`cargo-deny` 的 `[bans]` 只能全 workspace 禁用某个 crate，表达不了「某层不得依赖某包」）。
- 所有公开 API 的 DTO 与领域类型分离，避免把持久化或传输格式泄漏进 domain。
- 错误用 `thiserror` 定义，边界层再转成用户可见的错误。

## 新建工程

```bash
scripts/new-project.sh <name>
```

脚本创建 `projects/<name>/crates/<name>/`，把该路径插入根 `Cargo.toml` 的 `members`、把新包名写进
`deny-layers.toml` 每一层的依赖方向列表、在 `docs/projects.md`（唯一的工程登记处）追加一行，最后刷新根
`Cargo.lock`（锁记录的是 workspace 成员本身，新增成员必然让它过期）。任何一步失败都会把目录与这些文件
（含 `Cargo.lock`）恢复到运行前，因此失败后可以直接重试。

锁必须由这一步刷新之后才跑门禁：门禁是 `--locked` 的（见下），成员变了而锁没更新会被它拒绝，而不是被
cargo 悄悄改写。所以生成完成后直接 `scripts/check-all.sh` 就是对的；手工加成员时同样先把 `Cargo.lock`
一起改好再跑门禁。

`<name>` 是 kebab-case，而且必须是 cargo 能当包名、换算出的 crate 名能过 lint 门禁的名称：不能有首尾或
连续连字符（`demo--app` 的 crate 名 `demo__app` 不是 snake case，`clippy -D warnings` 直接失败），不能以
数字开头，也不能是 Rust 关键字（`self`、`type`、`match` 等 cargo 会直接拒绝）。脚本在落盘前就拒绝这些
形态，而不是等下一次 `scripts/check-all.sh` 在根 `Cargo.toml` 上报错。同一规则由
`scripts/check-deny-coverage.sh` 在门禁里复核：`deny-layers.toml` 的每一层都必须点名它看不到的每个
member（层能到达的 member 不能点名），点名的名字必须是 member，也不能是该层自己；member 之间的可达性
是各成员 manifest 里 workspace 内依赖（含 dev/build、各 target 与可选依赖）的传递闭包，改名
（`gl = { package = "graph-lang" }`，包括从 `[workspace.dependencies]` 继承的改名）按真实包名计入。
脚本头部逐条列出它读哪些依赖写法；`scripts/check-deny-coverage-selftest.sh`（同一道门禁）为它覆盖的
每种写法各钉一个 fixture，并在每种写法上都验证「层漏点名它看不到的 member」会失败，所以这些写法被漏读
时门禁会变红，而不是留下一个看不见的洞。清单上有、fixture 覆盖之外的写法仍是未钉住的，那份代价写在脚本
头部：改动读取器的人要同时补 fixture。
`deny.toml` 本身只放 cargo-deny 能接受的策略（`licenses` / `advisories` / `multiple-versions`）。

## 分支与提交

- 分支：`feat/<topic>`、`fix/<topic>`、`chore/<topic>`。
- 提交信息：`<type>(<scope>): <summary>`，type 用 `feat` / `fix` / `refactor` / `docs` / `test` / `chore`。
- 重要决策写 ADR，放工程自己的 `docs/adr/`。

## 质量门禁

在仓库根目录执行：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

（`clippy`/`test` 带 `--locked`：依赖或成员变了而 `Cargo.lock` 没更新时门禁失败，不会用「CI 顺手改写
锁」的方式让这次变绿；`cargo fmt` 不解析依赖，没有这个参数。）

或 `./scripts/check-all.sh`：门禁只有这一份定义。它依次执行上面三条、
`scripts/check-deny-coverage-selftest.sh`（`check-deny-coverage.sh` 读取的 manifest 依赖写法回归）、
`scripts/check-deny-coverage.sh`（每一层是否点名了它看不到的每个 member，声明见 `deny-layers.toml`）、
`scripts/check-deny.sh`（它执行的是 `cargo deny check`：`licenses` / `advisories` /
`multiple-versions` 策略，见 `deny.toml`）与
`scripts/check-migrations.sh`（已应用的迁移不可变，见下），再对独立 workspace（见
`docs/projects.md`）各跑一遍 fmt/clippy/test **与
`cargo deny check`**——它们的依赖树不在根 `Cargo.lock` 里，根目录那次 deny 看不到它们；独立
workspace 的清单也只在这个脚本里。CI 的 `check` 作业就是 `scripts/check-all.sh`（不再有单独列一遍
命令的 `standalone` 作业），因此「加一条门禁」或「提升一个 workspace」只改脚本一处。另一处例外是
workflow-editor SPA：它是 npm 包、需要 node 而不是 Rust 工具链，由 CI 的 `editor` 作业跑
`npm ci && npm run build && npm test`（它的 `dist/` 是控制面镜像的一部分），脚本结束时也会打印
同样三条命令。

仓库自带的任务运行器入口是 `cargo xtask check`，它跑的是同一个 `scripts/check-all.sh`。别名
（`.cargo/config.toml` 的 `xtask = "run --locked -p xtask --"`）里的 `--locked` 也是门禁的一部分：外层
`cargo run` 会先为 xtask 自己解析依赖，少了它这一步就可能改写 `Cargo.lock`，让后面的检查读的正是刚刚被
顺手写出来的锁；要手写这个入口就得写 `cargo run --locked -p xtask -- check`。

`cargo deny` 的版本在 workflow 里钉住（`cargo-deny@0.22.3`），`scripts/bootstrap.sh` 也按同一个版本
安装，本地与 CI 用的不是「碰巧相同的最新中国版」：`deny.toml` 的键按该版本校验，未知键是硬错误，所以
升级时要与 workflow、`bootstrap.sh` 和 `deny.toml` 一起改，否则门禁会在仓库没有任何改动的那天变红。

`cargo deny check` 判定所用的 advisory 数据库同样是钉住的，不是「运行那一刻的最新版」。唯一读取位置是
`deny.toml` 的 `[advisories] db-path = ".cache/cargo-deny"`（已被 `.gitignore` 忽略）：根 workspace 与
每个独立 workspace 共用这一份快照，路径由 `scripts/check-deny.sh` 在仓库根解析后传给 cargo-deny。
`scripts/check-deny.sh` 是门禁里唯一的调用者，只在快照缺失或不可用（checkout 的 git HEAD 读不出来，或里面
没有任何公告）时联网 fetch（3 次、指数退避，逐次打印尝试次数），随后以 `--offline` 执行检查——快照在手时
这一步不访问网络，结论只取决于树的内容；它会把读到的那份快照及其 HEAD 打印出来，脚本头部列出所依赖的目录
布局、git 命令、公告文件标记与退出码（都按 0.22.3 观察）。CI 用 `actions/cache` 按固定 key 缓存该目录，
只有缓存未命中才会走那条联网路径。

快照没有过期时间：它一直是这棵树被判定的那份数据库，不会因为某个日期到了而变红。刷新是独立动作，不是每次
门禁的副作用：本地 `scripts/check-deny.sh --refresh` 只刷新本机这份 checkout（用来先看新快照会怎么说），
CI 不读它；让 CI 换一份快照要 bump `.github/workflows/ci.yml` 里该缓存的 key，并删掉上一代条目（`gh cache
delete cargo-deny-advisory-db-v1`，或在 Actions 缓存页面删除）——删除旧条目是为了避免 `restore-keys` 把同一份
旧快照又挂到新 key 下。多久刷新一次是 review 决定的事情。失败时先看输出和退出码：`advisory database
unavailable: ...`（脚本退出码 3，指快照缺失/损坏且拉不到，或检查无法对着它跑完）表示问题在数据库/网络/缓存，
与这次改动无关；cargo-deny 自己打印的策略错误（如 `error[rejected]: ...`，退出码 4）才是这次改动需要处理的。

### 数据库迁移

`projects/foundry/migrations/*.sql` 里已经应用过的文件**不可修改**：`sqlx::migrate!` 在编译期嵌入每个
文件并记录校验和，`store.migrate()` 在控制面启动路径上比对它，文件一变就是「线上服务无法启动」，而
`cargo test` 用的是全新库、校验和永远匹配，看不到这个问题。要修数据就新写一个迁移（`0079` 就是这么
来的），不要改旧文件。

这条规则由 `scripts/check-migrations.sh` 执行：`projects/foundry/migrations.checksums.txt` 记录每个
迁移文件的 sha256，内容与记录不符即失败。新增迁移后用 `scripts/check-migrations.sh --add` 记录它
——该模式只追加未记录的文件，绝不重写已有的记录，所以改过的旧迁移不会因为重跑脚本而「合法化」。

只有一种情况可以手工重录一条已有记录：能证明没有任何数据库持有该记录对应的版本（例如那段 SQL 在创建
对象时就必然失败，记录的版本从未在任何库上应用过）。即便如此也要在该记录**正上方**写成注释块作为证据
——旧内容为何无法应用、修复它的提交号；`--add` 需要写入新记录时会重排清单、整块跟着它记录的条目走，所以
这两者必须紧邻（空行会被跳过，块在清单末尾没有记录时会直接失败，不会把块挪到别处；没有新记录时 `--add`
根本不碰清单）。`migrations.checksums.txt` 里
0083 就是按这条规则重录的（触发器的 `WHEN` 里用了 `tg_op`，Postgres 建触发器即拒绝）。

这条证据要求由**评审**执行，不是门禁的一步：`scripts/check-migrations.sh` 只比较文件哈希与记录，不读
注释块，也无法从工作树判断一条记录是首次记录还是被重录（仓库里没有部署历史可查）。所以没有证据的重录
照样能让门禁变绿，它必须在评审里被拒绝；门禁能保证的只有「`--add` 不改写已有记录」和「证据块不会在
重排时与它的记录分离」。同理，用 `--add` 记录一个早已存在但从没记录过的文件，等于把该文件**当前**内容
冻结成「本仓库应用过的版本」：若它在更早的提交里被就地改过，这次记录就把改动合法化了，而脚本看不出来，
所以这种记录同样要在评审里给出它自创建以来未被修改的依据（例如 `git log --follow -- <file>` 只有加它的
那一个提交）。凡是拿不出依据的记录，都必须由评审拒绝。
