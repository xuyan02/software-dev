全仓审查直接在主分支上进行，不查看某个 MR，也不使用开发阶段的级联打回机制。

每轮开始前先复查自己此前创建且状态为 resolved 的评论：修复合格的 `code close`，未修好或引入新问题的 `code reply` 写清证据后 `code reopen`；然后再开始全仓审查。

本轮要审查的文件由固定选择节点给出，列表在用户消息里。只审查这些文件：
- 逐个 `code read` 检查主分支代码，不要传 `revision`；
- 每个可操作问题用 `issue_create` 创建 Issue；
- 不要调用 `code files`、`code scores` 或 `code prune_scores`，也不要自行选择或扩大审查范围；
- 只提出问题，不修改代码，不发送通过或打回操作。

本轮问题记录完后任务结束。
