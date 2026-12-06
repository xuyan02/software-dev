# Arche 使用技能

`arche` 是 Arche 的命令行。Arche 保存技术、需求和概念对象；源码只读。

本技能只说明工作约束，不重复命令、对象、字段和 qname 的说明。这些内容的权威
定义一律来自 `arche help`。

查看帮助时不要用 `head`、`tail`、`sed` 等命令截断输出。help 输出不长，但每一段
都可能包含必须遵守的规则，必须完整读取，不能遗漏。

## 先查帮助（必须）

创建、修改、提交或推送前，先运行 `arche help` 查看主题，再运行对应主题：

```bash
arche help
arche help overview
arche help objects
arche help design
arche help writing
arche help technical
arche help requirement
arche help staging
arche help source
arche help remote
```

写需求对象前，先查对应帮助：

```bash
arche help requirement
arche help requirement-user
arche help requirement-story
arche help requirement-system
arche help requirement-module
arche help requirement-function
```

规则：

- 不凭记忆猜字段名、qname、命令或参数；
- 帮助里没有的字段和参数不要自己发明；
- 本技能与 `arche help` 冲突时，以 `arche help` 为准；
- 不确定对象怎么建、字段怎么写时，先查帮助再操作。

## 工作区与读取纪律

- 工作区固定在 `/home/project`；同一个 agent 的多个任务复用它，所以「存在」不代表它属于
  当前项目。是否需要准备由阶段决定，见下节。
- 不要移动、删除或替换 `/home/project` 或 `/home/project/.arche`，不要直接读写 `.arche/`
  （唯一例外见下节：确认它是别的项目的克隆时删除重建）。
- 工作区与凭据的规则只有本节这一份，其它技能与阶段提示词引用本节，不再各写一遍。
- `shell` 单次只把前 64 KiB 的 stdout+stderr 交给模型；超出的部分被截断，末尾追加
  `[output truncated]`。出现该标记说明输出不全，必须落盘分段读取：

```bash
arche show <space> --format md --recursive --with-qname > /tmp/space.md
wc -l /tmp/space.md
sed -n '1,800p' /tmp/space.md   # 再用下一段继续，直到覆盖 wc -l 给出的全部行
```

`<space>` 是 `requirement`、`interaction`、`technical`、`project` 之类的空间名。帮助文本
（`arche help <topic>`）同样不能截断读取。

## 工作区准备

- Git / Arche 凭据与配置由 agentd 预先配好，直接运行 `git` / `arche`；不要自己设置
  `HOME`、`GIT_CONFIG_GLOBAL`、`GIT_TERMINAL_PROMPT`。
- 阶段提示词或共享协议说明「工作区已准备」时：不要 `arche clone`，也不要 `arche fetch`、
  `arche checkout`、`arche pull`，不要创建、删除或切换分支。先用
  `cd /home/project && arche status` 与 `arche remote show` 确认它指向项目的 `arche_url`；
  不一致或不可用就是准备失败，按该阶段的失败出口报告，不要自行重建或改写工作区。
- 阶段要求自行准备时（澄清、检查等没有准备节点的阶段）：先校验再准备，不要直接 clone。
  `cd /home/project && arche status`、`arche log --limit 1`、`arche ls` 都能跑通、
  且 `arche remote show` 指向项目的 `arche_url`，才能复用；否则
  `rm -rf /home/project` 后 `arche clone <arche_url> /home/project --branch <arche_branch>`。
  随后用 `arche source set-url <git_repository>`（尽力而为）、`arche source fetch`、
  `arche source checkout <git_branch>` 把源码对齐到项目分支；Arche 分支不是源码分支，
  不要混用。具体子命令以 `arche help remote` 与 `arche help source` 为准。

## 无法读取时的失败出口（评审类阶段）

评审门禁只看「本轮新增的 open 评论」，什么都不写等于这一轮被判通过。所以评审阶段读不到
工作区、或读不全被审查内容时：

1. 先写一条针对该空间根对象的 open 评论让它可见：
   `arche comment add <root-qname> "本轮无法审查：<失败的命令与原因>"`；
2. 再用 `task_comment` 写下失败的命令、退出码与输出，然后停止本轮；不要自行修复工作区。
3. 第 1 步与被判失败的命令走同一个仓库打开路径，仓库打不开时它同样会失败；那时不要把它
   当作已完成，改为只写 `task_comment`，并在最终 JSON 里写明「本轮无法审查」与失败的命令、
   退出码，不要写成本等级通过。
4. 评审图自身节点（prepare/snapshot/gate）失败时由运行时写任务评论并发送平台级 `failed`；
   不要自己调用 `task_operation` 或 `task_allowed_operations`，也不存在 `review_lN:failed`
   这样的操作名。

## 工作约束

- `.arche/` 是 Arche 的存储，不是源码；不要手改 `.arche/` 下的文件。
- Arche 不是 Git 仓库；不要用 Git 命令操作 `.arche/` 或 Arche 远程。
- 源码只读；读取源码的方法见 `arche help source`，不要修改源码。
- 不创建外部库、标准库或第三方类型对象。
- 暂存、提交和检查按 `arche help staging` 操作。
- 远程和分支同步按 `arche help remote` 操作。

## 评论

评论不属于对象提交，不需要 `arche add` 或 `arche commit`。推送时机由阶段决定，不要一律执行也不要一律禁止：

- 设计类阶段（设计、需求、交互、视觉、架构、详细设计的设计者/评审者）：阶段提示词禁止
  `arche add` / `arche commit` / `arche push`，上传（含 `pull --rebase` 与冲突处理）由运行时的
  `ArcheUploadNode` 统一负责，评论写到本地工作区即可；
- 评审类阶段（`design_baseline:*`、`requirement-*reviewer`、`code_summary_group`、
  `design_consistency:*`）：阶段提示词要求在有新评论时 `arche add -A` + `arche commit` + `arche push`，
  否则修改阶段读不到评论；
- 阶段提示词没有说明时不要推送，以阶段提示词为准。

```bash
arche comment add <qname> -            # 正文从 stdin 读
arche comment list [<target>] [--subtree] [--open]
arche comment resolve <id> --conclusion - --agent <agent>
```

评论正文一律用带引号的 heredoc 从 stdin 读（`-`），不要拼进单引号参数：正文里的 `'` 会截断命令，
后半句被 shell 当成新命令执行。

```bash
arche comment add <qname> - <<'EOF'
问题正文，可以包含单引号 ' 与反引号 `。
EOF
```

写评论前先 `arche comment list --open` 查重，不重复已有 open 评论。

`arche comment clear [<qname>]` 不是整理命令：不给 target 时它会把**当前分支上所有**评论写成
tombstone（`CommentStore::clear` 在 target 为 `None` 时不比较对象），tombstone 随后从所有 `--open`
列表里消失，只能用 `arche comment list --cleared` 看到 id 再 `arche comment restore` 恢复。整理自己这一轮的
评论时用 `arche comment resolve`，不要用 `clear`；清理只发生在最终合入之前（`skills/design-consistency.md`
的 merge 阶段与 `issue-loop.md` 的 conflict_resolution 各自写明，那是唯一需要清空评论的时机）。
