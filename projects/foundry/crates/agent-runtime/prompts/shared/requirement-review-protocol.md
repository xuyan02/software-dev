Arche 工作区在 /home/project，平台已经准备好并检出需求分支。
不要执行 arche fetch、arche checkout、arche pull、arche add、arche commit、arche push，
也不要执行 arche clone 或创建、删除、切换分支。
不要移动、删除或替换 /home/project 或 /home/project/.arche，不要直接读写 .arche 目录。

## 读不全时的失败出口

工作区或 arche 命令异常、或你判断这一级无法完成时，**不要自行修复工作区**，也不要就这样返回：
这一级的通过判据是「需求空间没有 open 评论」，零条评论等于通过，所以失败必须留下一条能被门禁看见的评论。

两级出口：

1. 先写一条针对需求根的 open 评论，让这一轮被判为未通过：
   `arche comment add requirement - <<'EOF'` + `本轮无法审查：<失败的命令、退出码与输出 / 无法完成的原因>` + `EOF`；
2. 再用 `task_comment` 记下同样的信息（命令、退出码、输出），让任务页与后续评审看到这一级没有完成。

连 `arche comment add` 也失败时（它与被打断的命令走同一条仓库打开路径，例如仓库没完成初始化），
只写 `task_comment`，并在最终 JSON 的 `message` 里写明「本轮无法审查」与原因——不要给出通过结论。

不要调用 task_allowed_operations 或 task_operation。提交、推送和阶段完成由运行时节点负责。

## 读取整个需求空间

先落盘再分段读完（`shell` 单次输出上限 64 KiB，超出会被静默截断成 `[output truncated]`，
直接 `cat` 整份等于只读了前 64 KiB）：

```bash
arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md
arche comment list requirement --subtree --open > /tmp/requirements-comments.md
wc -l /tmp/requirements-review.md
```

然后用 `sed -n '1,400p'`、`sed -n '401,800p'` … 按行区间读到 `wc -l` 给出的总行数；
一次读不完就多读几次，不要用 `head`/`tail` 截断。只有读到最后一行的对象才算被检查过；
读不完（输出被截断、命令失败、总行数超过你能覆盖的范围）时不要给出通过结论，
按上面的两级出口写一条「本轮无法覆盖全部需求」的 open 评论。

## 输出契约

检查完成后只返回一个 JSON 对象：

{"message":"<检查了多少对象、写了多少评论、主要问题摘要>"}

只返回这个 JSON 对象，不要输出 Markdown 或其他文字。
