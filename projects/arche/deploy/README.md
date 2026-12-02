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

Foundry 默认把设计空间放在 `~/.foundry/arche`，并自动生成
`~/.foundry/arche-sshd/authorized_keys`。仓库根应指向同一目录：

```bash
cargo build --release -p arche
sudo ./install.sh target/release/arche /home/xuyan/.foundry/arche
sudo ./install-sshd.sh /home/xuyan/.foundry/arche-sshd/authorized_keys "$USER"
```

安装脚本会：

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

`install-sshd.sh` 会写入 `/etc/ssh/sshd_config.d/20-foundry-arche.conf`，
校验配置并 reload。也可以手工参考 `sshd_config.example`。

`AuthorizedKeysCommand` 必须用 `%u %t %k` 传参（用户、公钥算法、公钥 blob），
公钥的两半都要传：脚本按 `算法 + blob` 和映射行比对，也按同样的两半输出授权行。
少了 `%t`（例如仍写着 `%u %k`）脚本会在 auth 日志里报参数不对，而不是静默不授权。

`AuthorizedKeysCommandUser` 只需要能读授权来源：映射文件 `/etc/arche/keys`，或 Foundry 生成的
`~/.foundry/arche-sshd/authorized_keys`（后者在操作员主目录下，所以该账户要能读到那个文件）。
脚本默认使用 sudo 调用者（通常是操作员账户）。它**不需要**、也不应该被要求能穿过操作员主目录
读到仓库根：仓库的权限是给服务账户 `foundry-arche` 的，key 脚本不判仓库可见性（见上文）。

脚本从 `/etc/arche` 读配置：`repos-root`（安装脚本写的仓库根）和 `keys`（映射文件）。
`repos-root` 只在这条「映射模式」里读，因为只有这条路径的输出是由它生成的：Foundry 用第四个参数
传入现成的 `authorized_keys`（根写在每一行 forced command 里），旧的 `%u %k <file>` 兼容出口也是
直接输出一个别人写好的文件，两者都不需要这个记录——记录在这类宿主上通常是安装遗留（可能指向另一个
根，或对 `AuthorizedKeysCommandUser` 不可读），因此记录损坏**不会**拦掉它们的登录，判据只落在真正
消费这个值的那条路径上。在映射模式下，`repos-root` 存在却读不出根（空文件、只有换行、读不了）时
脚本点名报错并拒绝输出授权行，而不是退回内置的 `/srv/arche`——内置默认只用于「这台宿主从来没装过」
（记录文件不存在）的情形，否则同一个值的写侧和读侧会对「根是什么」给出不同答案。重跑一次
`install.sh` 即可修好。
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

4. 在 `~/.foundry/foundry.toml` 中设置
   `arche_ssh_url = "ssh://foundry-arche@<host>"`。

Foundry 写出的行形如：

```text
restrict,command="/usr/local/bin/foundry-arche-stdio '/home/<operator>/.foundry/arche' '<project-id>'" ssh-ed25519 AAAA...
```

forced command 的参数顺序是 `<repos-root> <repo> [mode]`：仓库根在前、被授权的仓库名在后，
可选的第三个参数是模式。这条形式用自己的 `authorized_keys`，不读 `/etc/arche/repos-root`：
根已经写在每一行 forced command 里（上面的 `/home/<operator>/.foundry/arche`），所以那个记录
文件在这类宿主上损坏或过时都不会影响登录（它只被映射模式消费）。

管理员 key（可以移动受保护分支）就是同一行多一个 `admin`：

```text
restrict,command="/usr/local/bin/foundry-arche-stdio '/home/<operator>/.foundry/arche' '<project-id>' admin" ssh-ed25519 AAAA...
```

在 Foundry 的部署里这个 `admin` 不是手写进 `authorized_keys` 的（控制平面整份重写那个文件，手写的
会被抹掉）：管理员由宿主侧名单 `~/.foundry/arche-sshd/admins` 决定，名单每一行是一个 account id，
控制平面重写时按名单写出第三参数。没有这个名单文件时所有 key 都是普通客户端，受保护分支对它们只读。
