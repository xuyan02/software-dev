# Arche 设计空间使用技能

`arche` 是 Arche 设计空间的命令行。设计空间保存技术、需求和概念对象；源码只读。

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

## 工作约束

- `.arche/` 是设计空间，不是源码；不要手改 `.arche/` 下的文件。
- 设计空间不是 Git 仓库；不要用 Git 命令操作 `.arche/` 或设计空间远程。
- 源码只读；读取源码的方法见 `arche help source`，不要修改源码。
- 不创建外部库、标准库或第三方类型对象。
- 暂存、提交和检查按 `arche help staging` 操作。
- 远程和分支同步按 `arche help remote` 操作。

## 评论

评论不属于对象提交，不需要 `arche add` 或 `arche commit`；写完评论直接推送：

```bash
arche comment add <qname> '<问题>'
arche comment list [--open]
arche comment resolve <id> --conclusion '<结论>' --agent <agent>
arche comment clear [<qname>]
arche push
```
