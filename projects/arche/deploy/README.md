# Arche SSH 部署

这套脚本把 Arche 仓库通过宿主 `sshd` 暴露给智能体，每个公钥只能访问一个仓库。

## 组成

```text
foundry-arche-stdio             forced command，校验客户端请求的仓库
foundry-arche-authorized-keys   AuthorizedKeysCommand，按公钥输出授权行
sshd_config.example             sshd 配置示例
install.sh                      安装脚本
install-sshd.sh                 安装 sshd drop-in 并 reload
```

## 安装

先装服务文件（两种部署都要）。下面的命令都以**仓库根**为当前目录：工作区只有一个 `target/`
（在仓库根），脚本却在 `projects/arche/deploy/` 下，所以脚本用相对仓库根的完整路径：

```bash
cargo build --release -p arche
sudo projects/arche/deploy/install.sh target/release/arche "$HOME/.foundry/arche"
```

最后一个参数是仓库根，按部署选：Foundry 用它的 `arche_root`，通常是 `~/.foundry/arche`（上面
就是）；standalone 通常是 `/srv/arche`。它必须是**绝对路径**（`"$HOME/..."` 由当前 shell 展开成
绝对路径）：`install.sh` 会把这个值写进授权行并由另一个进程在另一个工作目录里读，相对路径会被
它以退出码 64 拒绝。

然后按 key 从哪里来选**一种**，只装一份 sshd 配置。

两种部署有同一个前提：`/etc/ssh/sshd_config` 里必须有一行
`Include /etc/ssh/sshd_config.d/*.conf`（且不在任何 `Match` 块内）。没有这一行时，写进
`/etc/ssh/sshd_config.d/` 的文件根本不是 sshd 配置的一部分：`sshd -t` 不会看它（里面的语法错误也
发现不了），`systemctl reload` 照样成功。所以 `install-sshd.sh` 写完之后会用
`sshd -T -C user=foundry-arche,host=<h>,addr=<a>` 问 sshd「你实际会用哪条
`AuthorizedKeysCommand`」，对不上就把刚写的 drop-in 删掉、不 reload、以退出码 65 结束并说明是缺
`Include` 还是别的文件先生效，而不是报告一次成功的安装；`install.sh` 收尾同样用这条命令报告 sshd
实际生效的那一条，一条都没有时明确说「这些文件 sshd 一个都不读」。

`/etc/ssh/sshd_config.d` 目录本身也未必存在：`Include` 的通配匹配不到文件时 sshd 不报错（`sshd -t`
照样通过），所以「有 `Include` 行、但没有这个目录」是合法的宿主状态（RHEL/CentOS 7、Debian 9 这类
发行版默认不带 `sshd_config.d`）。两条部署里保证它存在的是不同的那一方：`install-sshd.sh` 在写之前
自己用 `install -d -m 0755` 把它建出来（这个路径存在但不是目录时点名拒绝，退出码 65，不会把文件
写穿过去），因为「sshd 不读这个文件」而撤销 drop-in 时把本次建的目录一并删掉，宿主保持原样；
`install.sh` **不**碰这个目录（它的 `config_dir` 是 `/etc/arche`，`/etc/ssh/sshd_config.d` 在它那里
只用于扫描已装配置和打印提示），所以 standalone 部署那一步的写入命令自己带 `-D`（`-D` 把缺失的
目录按 0755 建出来，与 sshd 自己的目录一致；不带 `-D` 的 `install -m 0644` 会以
`cannot create regular file ...: No such file or directory` 结束、什么都没装，而且这条 shell 错误
不指向成因）。`install.sh` 的收尾报告在这类宿主上会点名「这个目录还不存在」以及该用哪条命令建。

- **Foundry 部署**（控制平面写 key；`arche_root` 默认就是 `~/.foundry/arche`）：

  ```bash
  sudo projects/arche/deploy/install-sshd.sh "$HOME/.foundry/arche-sshd/authorized_keys" "$USER"
  ```

  两个参数都指运行这条命令的操作员：`$HOME` 是控制平面写那份文件的目录，`$USER` 是 drop-in 里
  `AuthorizedKeysCommandUser` 的取值（不给这个参数时脚本用 `SUDO_USER`）。两者必须配对——
  `AuthorizedKeysCommandUser` 要能读到这份 `authorized_keys`，所以它应当是文件的所有者，也就是
  控制平面运行的那个操作员账户；本文其它示例里的 `<operator>` 就是同一个账户，只需按本机换一次。
  脚本会以该账户的身份 `test -r` 这个文件，读不到时以退出码 77 结束。

  **这个文件是控制平面写的**：它在每次启动时都会写一遍
  `~/.foundry/arche-sshd/authorized_keys`（`refresh_authorized_keys` →
  `write_atomic`，一把 key 都没有时也会写出一份空文件），所以全新宿主上它只在控制平面跑过一次
  之后才存在。`install-sshd.sh` 要先确认「那是这份文件本身」和「`AuthorizedKeysCommandUser`
  能读它」，所以在这个文件还不存在时会以退出码 64 结束，并明确说「还没生成，先启动一次控制平面，
  或者用**操作员自己的身份**建一个空文件」（`install -D -m 0644 /dev/null <path>`，不要加 `sudo`：
  root 建出来的 0600 文件后面那条 `runuser -u "$USER" -- test -r` 过不了，而控制平面自己写出的是
  0644）；`-D` 是必需的，因为 `~/.foundry/arche-sshd` 目录也是控制平面建的（`ensure_dir`，0755），
  全新宿主上和文件一起不存在，带 `-D` 才能一并建出来，只写 `install -m 0644` 会以
  `No such file or directory` 结束、什么都不建；操作顺序因此是「先启动一次控制平面（或先建空文件）
  → 再装 drop-in」，`projects/foundry/docs/operations/runbook.md` 的「安装或更新」一节给的是同一
  顺序，反过来先配 sshd 会在第一次部署时停在这一步。

  它写出的 `/etc/ssh/sshd_config.d/20-foundry-arche.conf` 把控制平面那份
  `authorized_keys` 作为**第四个参数**交给 `foundry-arche-authorized-keys`，脚本把这份文件
  原样交给 sshd。参数必须是绝对路径，且路径里不能有空白、引号或反斜杠：它原样进
  `AuthorizedKeysCommand` 那一行，sshd 按空白切分、并从自己的工作目录启动该命令，所以相对路径或
  带空白的路径会指向另一个文件（脚本在写 drop-in 之前拒绝，退出码 64）。它还必须**是那份文件
  本身**——一个普通文件，不能是它的目录（`~/.foundry/arche-sshd` 目录里既有
  `authorized_keys` 也有 `admins`，很容易少写结尾的 `/authorized_keys`）：`-r` 对目录同样为真，
  而登录时 key 脚本是用 `cat` 读这个路径的，`cat` 对目录报 `Is a directory`、以非 0 退出，
  stderr 在 sshd 下被丢弃——安装会报告成功、`sshd -T` 也「校验通过」（它比的是参数字符串），
  但每一把 key 都不可用且宿主侧没有任何记录。所以脚本对目录或非普通文件同样在写 drop-in 之前
  拒绝（退出码 64），key 脚本自己在第四个参数不是文件时也会往 auth 日志写一条点名该路径的记录。
  这条形式**不读**
  `/etc/arche/keys`：往里面加 key 不会有任何效果（这个文件在
  那种宿主上留有条目时，脚本会在 auth 日志里点名「那些条目不被读取」）。key 由控制平面按项目
  写，管理员由 `~/.foundry/arche-sshd/admins` 决定（见「Foundry 集成」）。
- **standalone 部署**（宿主自己维护 key 列表）：往 `/etc/arche/keys` 加 key（格式见「授权公钥」
  一节），再把 `sshd_config.example` 装成 `/etc/ssh/sshd_config.d/arche.conf`（**不带**第四个
  参数）并 reload sshd；不要跑 `install-sshd.sh`。这条写入不用脚本，命令要自己带 `-D`——它建的
  就是上面那个可能不存在的目录：

  ```bash
  sudo install -D -m 0644 projects/arche/deploy/sshd_config.example /etc/ssh/sshd_config.d/arche.conf
  sudo systemctl reload ssh   # 或 sshd
  ```

  `-D` 建出缺失的 `/etc/ssh/sshd_config.d`（0755，与 sshd 自己那个目录一致）；只写
  `install -m 0644` 会以 `No such file or directory` 结束、什么都没装，而这正是「有 `Include` 行、
  没有目录」的宿主上的第一次写入。

不能两份都装：`sshd` 对同一个 `Match` 块里的每个参数只取它读到的第一份，
`/etc/ssh/sshd_config.d/*.conf` 按文件名字典序读入，`20-foundry-arche.conf` 排在 `arche.conf`
前面——两份都在时 Foundry 那份生效、映射文件里的 key 永远不被读取（反过来改名成 `10-arche.conf`
就是控制平面发的 key 全部失效）。因此 `install-sshd.sh` 发现已经有别的 sshd 配置点名
`foundry-arche-authorized-keys` 时会拒绝安装（退出码 65，并指出要删什么：drop-in 可以整份删，
`/etc/ssh/sshd_config` 是主配置，只能删掉/注释掉里面那条 `AuthorizedKeysCommand`（以及你加的那个
`Match User foundry-arche` 块），文件本身和它的 `Include` 行都要留着）；`install.sh` 结束时
会把当前配置里那几条 `AuthorizedKeysCommand` 打印出来，按参数形态逐条说明它在服务哪份 key 来源：
`%u %t %k` 是映射文件（`/etc/arche/keys`），`%u %t %k <file>` 是那份现成文件（映射文件不被读），
旧形式 `%u %k <file>` 是直接 `cat` 那个文件（映射文件不被读，应改写成 `%u %t %k`），其它形态则
说明「不知道它服务哪一份」而不是断言映射文件；多于一条时明确警告「只有第一份会被读」。

安装脚本还会：

- 创建 `foundry-arche` 服务账户（shell 为 `/bin/sh`，forced command 仍受限）；
- 安装 `arche` 和两个包装脚本到 `/usr/local/bin`；
- 创建仓库根和 `/etc/arche/keys`；
- 把仓库根记录到 `/etc/arche/repos-root`：`sshd` 启动 `AuthorizedKeysCommand` 时带的是
  sshd 自己的环境，仓库根没有别的传递方式，`foundry-arche-authorized-keys` 从这里读回安装时
  用的那个根，forced command 因此指向同一个目录。仓库根必须是绝对路径（脚本会 `pwd -P`
  规范化成它指的真实目录再使用）：这个值要被另一个进程在另一个工作目录里读，相对路径在那里
  必然解析成别的地方。校验作用在**落盘的那个值**上——参数先查一遍，`pwd -P` 之后对规范化后的
  真实路径再查一遍（符号链接可以指向一个名字含 `'`/`"`/`\`、回车或换行的目录），含这些字符的根会被
  明确报错拒绝，而不是写出一条按别的意思执行的授权行。这个文件用「临时文件 + rename」落盘（和
  服务端发布自己的文件一样），一次写失败不会把它截成空文件：读侧把「文件存在但读不出根」当作
  记录损坏，点名报错并拒绝输出授权行，而不是悄悄退回内置的 `/srv/arche`；
- 在可用时设置 POSIX ACL，包括让服务账户穿过操作员主目录的 ACL。

要改根就重跑 `install.sh`（它会报出「root moves from ... to ...」），或者设
`ARCHE_REPOS_ROOT`——但它必须出现在 sshd 进程的环境里（例如
`systemctl edit ssh` 加 `Environment=ARCHE_REPOS_ROOT=...`），因为 sshd 没有按次传环境变量的
机制；这个值与 `repos-root` 文件里的根应保持一致。它也必须是**绝对路径**（`~` 不会被 sshd 展开）：
`foundry-arche-authorized-keys` 读到的根不是绝对路径时不会拼进 forced command，而是报出一条
点名来源的日志（`repository root '...' from ARCHE_REPOS_ROOT is not an absolute path`，或
`from /etc/arche/repos-root`）——否则它会被服务账户的工作目录解析成另一个路径。升级前用旧版
`install.sh` 装过的宿主上，`repos-root` 文件里可能还留着相对拼写，重跑一次 `install.sh` 即可。

仓库根或仓库目录不对时，**不**在 key 阶段判定：`foundry-arche-authorized-keys` 用的是
`AuthorizedKeysCommandUser`（低权限账户），仓库却属于服务账户 `foundry-arche`，以它的身份
「看不到这个目录」并不等于会话打不开它——在权限本来正确的部署上那样判会把全部登录拒掉。
判定放在 `foundry-arche-stdio`（由服务账户运行、就在 `arche serve` 之前）：它要求
`<repos-root>/<repo>/.arche` 存在，否则把原因写到 stderr——客户端能看到，例如
`foundry-arche-stdio: /srv/arche/project-a is not an Arche repository (no .arche
directory); create it with: arche init /srv/arche/project-a`。这个进程是**认证之后**由账户 shell
执行的会话命令，sshd 不会把会话输出写进 syslog，所以它同时用
`logger -t foundry-arche-stdio -p auth.warning` 把同一句话记进 auth 日志：宿主侧可用
`journalctl -t foundry-arche-stdio` 或 `grep foundry-arche-stdio /var/log/auth.log` 查原因，
不必只看客户端那一行。它不用 `exec` 换成 `arche serve`，而是把它作为子进程运行，因此「仓库打不开」
（ACL 被改、仓库格式比二进制新）这类发生在 wrapper 检查**之后**的失败也留有宿主侧记录：那种情况
记一条带退出码与仓库路径的行。日志里由客户端决定的部分（`SSH_ORIGINAL_COMMAND`、它请求的路径）
会先被换成可打印字符并限长，所以 auth 日志里的每一行都是宿主写下的一条：一个持有合法 key 的客户端
不能用换行插入一条看起来像 wrapper 自己的记录，也不能把日志灌满。

## 授权公钥

这一节只适用于 standalone 部署（sshd 配置里那一条 `AuthorizedKeysCommand` **不带**第四个参数）。
Foundry 部署用的是控制平面生成的 `authorized_keys`：`/etc/arche/keys` 在那种宿主上不被任何配置
读取，往里面加 key 不会生效（脚本发现这个文件里有条目时会在 auth 日志里点明这一点）。

编辑 `/etc/arche/keys`：

```text
ssh-ed25519 AAAAC3Nza... project-a
ssh-ed25519 AAAAC3Nza... project-b
ssh-ed25519 AAAAC3Nza... project-a admin
```

每行一个公钥和一个仓库名：公钥按 `算法 blob` 写（与 `authorized_keys` 一致），后面跟仓库名。
可选的第四段是这把 key 的模式：写 `admin` 就是管理员 key（可以移动受保护分支，
`foundry-arche-stdio <repos-root> <repo> admin`，见 `docs/design.md` §14.4），不写则是普通客户端。
第四段写了别的东西（例如 `Admin` 或其它字样）时脚本会拒绝该行并在 auth 日志里报错，而不是把它当
注释静默降级成普通客户端。

映射未命中时脚本不会静默：它会向 stderr（sshd 下是 auth 日志）写一条
`foundry-arche-authorized-keys: no entry ...`，可用 `journalctl -t foundry-arche-authorized-keys`
或 `grep foundry-arche-authorized-keys /var/log/auth.log` 查原因。仓库目录必须先是一个 Arche 仓库
（`arche init /srv/arche/project-a`，或由 Foundry 在 `arche_root` 下创建）：这条检查由
`foundry-arche-stdio` 做，原因见上一节；它的消息到客户端，并用
`logger -t foundry-arche-stdio` 记入 auth 日志（sshd 不记录会话输出）。

`foundry-arche-authorized-keys` 会输出：

```text
command="/usr/local/bin/foundry-arche-stdio '/srv/arche' 'project-a'",no-port-forwarding,no-agent-forwarding,no-pty ssh-ed25519 AAAAC3Nza...
command="/usr/local/bin/foundry-arche-stdio '/srv/arche' 'project-a' admin",no-port-forwarding,no-agent-forwarding,no-pty ssh-ed25519 AAAAC3Nza...
```

仓库根和仓库名都按壳层单词引用（单引号）：这条 command 是交给账户 shell 执行的命令串，
路径里有空格也不会被切成别的参数。因此含单引号、双引号、反斜杠、回车或换行的仓库根/仓库名会被
拒绝并报错，而不是写出一条按别的意思执行的授权行。

映射文件与 `repos-root` 都是按行读的：行尾的 CR（在 Windows 上保存成 CRLF 的文件）被当成行尾，
不是字段的一部分，所以 CRLF 保存的配置不会让仓库名或仓库根带上一个看不见的 `\r`
（否则授权行看着正常，每次登录却被判成「不是这把 key 的仓库」）。

因此客户端无法请求授权之外的仓库，也无法自己请求管理员身份：模式来自映射文件这一行。

## sshd

`install-sshd.sh` 会写入 `/etc/ssh/sshd_config.d/20-foundry-arche.conf`（Foundry 部署：把第四个
参数交给 key 脚本），校验配置并 reload；它发现已经有别的 sshd 配置点名
`foundry-arche-authorized-keys` 时会拒绝（退出码 65），因为 `sshd` 只用它为 `Match` 块读到的
第一条 `AuthorizedKeysCommand`，再装一份只会让其中一份空转。standalone 部署不跑它，而是把
`sshd_config.example`（不带第四个参数）装成 `/etc/ssh/sshd_config.d/arche.conf`，写入时用
`sudo install -D -m 0644 projects/arche/deploy/sshd_config.example /etc/ssh/sshd_config.d/arche.conf`
（在仓库根执行；`-D` 建出宿主上可能还没有的 `sshd_config.d`）。

`sshd -t` 只解析主配置和主配置 `Include` 的内容，所以它通过并不说明刚写的 drop-in 会被读到。
`install-sshd.sh` 因此在 `sshd -t` 之后读回 sshd 的有效配置（`sshd -T -C user=foundry-arche,...`），
只有拿到的 `AuthorizedKeysCommand` 正是它写出的那一条时才会 reload 并报告安装成功；否则删掉刚写的
drop-in、不 reload、退出码 65，并区分「主配置没有 `Include` 这个目录」和「别的文件先生效」两种原因。

写入与 `sshd -t` 这两步同样有交代：drop-in 先写成临时名（`*.conf` 之外的拼写，sshd 的 `Include`
不会读到）再改名，所以写失败（目录不可写、文件系统满或只读）不会截断已装的那一份，脚本以退出码
65 结束并说明宿主未被改动；`sshd -t` 失败时（这次写的内容或别的文件被拒，`sshd -t` 解析的是整份
配置）脚本同样以 65 结束、不 reload，并把这次写的 drop-in 撤回——这次之前该路径上已有的 drop-in
会放回，本次新建的目录一并删掉，`sshd_config.d` 里不会留下一份 sshd 拒绝的配置。

`AuthorizedKeysCommand` 必须用 `%u %t %k` 传参（用户、公钥算法、公钥 blob），
公钥的两半都要传：脚本按 `算法 + blob` 和映射行比对，也按同样的两半输出授权行。
少了 `%t`（例如仍写着 `%u %k`）脚本会在 auth 日志里报参数不对，而不是静默不授权。

`AuthorizedKeysCommandUser` 只需要能读授权来源：映射文件 `/etc/arche/keys`，或 Foundry 生成的
`~/.foundry/arche-sshd/authorized_keys`（后者在操作员主目录下，所以该账户要能读到那个文件）。
脚本默认使用 sudo 调用者（通常是操作员账户）。它**不需要**、也不应该被要求能穿过操作员主目录
读到仓库根：仓库的权限是给服务账户 `foundry-arche` 的，key 脚本不判仓库可见性（见上文）。
两个授权来源都必须是**文件本身**：`-r` 对目录同样为真，而映射文件是按重定向读、第四个参数是用
`cat` 输出，二者对目录都会失败且 stderr 被 sshd 丢弃，所以 key 脚本先判「是普通文件且可读」，
不满足时往 auth 日志写一条点名路径的记录（安装侧同理，但写成「不满足就点名停下」而不是「不是普通
文件就建一个」：`install.sh` 对 `keys` 按「普通文件 / 目录 / 其它非普通文件」三判，目录或 fifo 之类
点名并以退出码 74 结束——`install -m 0644 /dev/null <dir>` 会把目标当目录、往里面写 `null` 并退出 0，
于是安装报告成功而读侧只 warn「is a directory」、一把 key 都不服务；`install-sshd.sh` 在写 drop-in
之前拒绝目录与非普通文件）。

这条判据**不**把「`stat` 不到」报成「文件不存在」：`test -f` 要一次成功的 `stat`，而 `stat` 需要
祖先目录每一级都有 `x`（可穿行）权限；`AuthorizedKeysCommandUser` 是低权限账户
（`sshd_config.example` 里就是 `nobody`），那份 `authorized_keys` 又在操作员主目录下，
`HOME_MODE` 0700（近年发行版的默认）或收紧过的 `~/.foundry` 就足以让它看不见——此时「文件不在」
和「这个账户进不去」在脚本这一侧无法区分，于是脚本把两种成因合成一条、点名叫出它实际运行的账户
（`id -un`），并说明要给它什么权限（祖先目录 `x`、文件可读），而不是让人去改一个拼写没问题的路径；
`install-sshd.sh` 在安装期用 `runuser -u <AuthorizedKeysCommandUser> -- test -r` 判同一件事。

脚本从 `/etc/arche` 读配置：`repos-root`（安装脚本写的仓库根）和 `keys`（映射文件）。
`repos-root` 只在这条「映射模式」里读，因为只有这条路径的输出是由它生成的：Foundry 用第四个参数
传入现成的 `authorized_keys`（根写在每一行 forced command 里），旧的 `%u %k <file>` 兼容出口也是
直接输出一个别人写好的文件，两者都不需要这个记录——记录在这类宿主上通常是安装遗留（可能指向另一个
根，或对 `AuthorizedKeysCommandUser` 不可读），因此记录损坏**不会**拦掉它们的登录，判据只落在真正
消费这个值的那条路径上。在映射模式下，`repos-root` 存在却读不出根（是目录、空文件、只有换行、读不
了）时脚本点名报错并拒绝输出授权行，而不是退回内置的 `/srv/arche`——内置默认只用于「这台宿主从来
没装过」（记录文件不存在，且那个账户确实能看得到 `/etc/arche`）的情形，否则同一个值的写侧和读侧会
对「根是什么」给出不同答案。这个记录也是按重定向读的第三个文件，所以同样要「是普通文件」：`-r` 对
目录为真、而重定向读目录会以 `Is a directory` 失败（stderr 被丢弃），读出来的值会是空的、被报成
「记录为空」——`install.sh` 一侧因此同样按「目录 / 其它非普通文件 / 普通文件」三判并各自说明，
都以退出码 74 停下：目录要是先不判，`cat` 会在 `set -eu` 下抛一条 `cat: ...: Is a directory` 了事
（`mv` 也会把临时文件搬进那个目录），而 fifo 会让 `cat` 在没有任何输出的情况下永久阻塞（`-r` 对
它为真），指到 `/dev/zero` 的链接则会被一直读进命令替换。重跑一次 `install.sh` 即可修好。
`ARCHE_REPOS_ROOT`、`ARCHE_CONFIG_DIR`、`ARCHE_KEY_MAP` 可以覆盖它们，但这些是**进程级**环境
变量（sshd 的 `AuthorizedKeysCommand` 不按次收环境变量），只能设在 sshd 自己的环境里。

## 客户端

```bash
arche remote add ssh://foundry-arche@host/project-a
arche clone ssh://foundry-arche@host/project-a ./project-a
arche push
arche pull
```

clone 会从远程仓库继承已记录的源码 Git URL，不需要再传 `--source`。

客户端只执行：

```text
arche serve --stdio --root /srv/arche/project-a
```

客户端把路径作为 `--root` 的**一个参数原样**送出，不加任何引用（空格保留）：含单引号、双引号、反斜杠、
`;`、`$`、反引号、`&`、`|`、`<`、`>`、`(`、`)`、`*`、`?`、`[`、`]`、`{`、`}`、`#` 或控制字节的路径会在
客户端本地被拒绝并点名该字符——这些形态 wrapper 也无法匹配。

wrapper 从 `SSH_ORIGINAL_COMMAND` 取 `arche serve --stdio --root ` 之后的**全部字节**作为路径，与这把 key
对应的仓库逐字节比较：不切词、不解析引号、不展开通配。所以带引号的 `'/srv/arche/project-a'` 会被判成
`repository not allowed`（退出码 77）——客户端永不发送这一形态。`deploy/tests/arche-stdio-args.sh` 把这几条
规则（普通路径、仓库根带空格、带引号的形态、`;`/反引号不被执行）钉在 wrapper 上，运行方式：

```bash
sh projects/arche/deploy/tests/arche-stdio-args.sh
```

实际仓库路径由 forced command 固定，客户端传入的路径只用于校验。

## 注意

- 不要在该 `Match` 块里设置 `ForceCommand`，否则会覆盖按公钥生成的命令；
- `foundry-arche-authorized-keys` 的 `AuthorizedKeysCommandUser` 必须是低权限账户；
- 仓库目录建议使用 `umask 0002` 和 POSIX ACL；
- `.arche/config` 不应保留过期 remote URL。

## Foundry 集成

Foundry 新项目会在 `arche_root` 下创建 Arche 仓库，并由控制平面动态写入
SSH 公钥。接入宿主 sshd 时：

1. 安装 `foundry-arche-stdio`（本目录的 `install.sh`，或手动复制到
   `/usr/local/bin`）；
2. 让 `foundry-arche` 服务账户能读写 Foundry 的 `arche_root`（建议 POSIX ACL）；
3. 在宿主 sshd 的 `Match User foundry-arche` 块中，把 `AuthorizedKeysCommand`
   指向 Foundry 生成的 `~/.foundry/arche-sshd/authorized_keys`。可以复用
   `foundry-arche-authorized-keys`：

   ```text
   Match User foundry-arche
       AuthorizedKeysCommand /usr/local/bin/foundry-arche-authorized-keys %u %t %k /home/<operator>/.foundry/arche-sshd/authorized_keys
       AuthorizedKeysCommandUser <authorized keys user>
       PasswordAuthentication no
   ```

   `install-sshd.sh` 写出的就是这一形式。一条宿主上只能有一份这样的配置：映射模式那份
   （`arche.conf`，不带第四个参数）不能同时存在，否则其中一份永远不会被 sshd 读到。脚本虽然
   只服务 `foundry-arche`，账户判断仍在脚本里（`%u` 不是 `foundry-arche` 时不输出任何行并记一条
   auth 警告），所以即使这条指令被写在 `Match` 块之外，控制平面那份 key 也不会成为别的本地账户
   （包括 `root`）的登录 key。

4. 在 `~/.foundry/foundry.toml` 中设置
   `arche_ssh_url = "ssh://foundry-arche@<host>"`。

Foundry 写出的行形如：

```text
restrict,command="/usr/local/bin/foundry-arche-stdio '/home/<operator>/.foundry/arche' '<project-id>'" ssh-ed25519 AAAA...
```

forced command 的参数顺序是 `<repos-root> <repo> [mode]`：仓库根在前、被授权的仓库名在后，
可选的第三个参数是模式。这条形式用自己的 `authorized_keys`，既不读 `/etc/arche/repos-root`
（根已经写在每一行 forced command 里，上面的 `/home/<operator>/.foundry/arche`，所以那个记录
文件在这类宿主上损坏或过时都不会影响登录），也不读 `/etc/arche/keys`（映射模式才读它；这个文件
在 Foundry 宿主上留有条目时脚本会在 auth 日志里点明「不被读取」）。

管理员 key（可以移动受保护分支）就是同一行多一个 `admin`：

```text
restrict,command="/usr/local/bin/foundry-arche-stdio '/home/<operator>/.foundry/arche' '<project-id>' admin" ssh-ed25519 AAAA...
```

在 Foundry 的部署里这个 `admin` 不是手写进 `authorized_keys` 的（控制平面整份重写那个文件，手写的
会被抹掉）：管理员由宿主侧名单 `~/.foundry/arche-sshd/admins` 决定，名单每一行是一个 account id，
控制平面重写时按名单写出第三参数。没有这个名单文件时所有 key 都是普通客户端，受保护分支对它们只读。
