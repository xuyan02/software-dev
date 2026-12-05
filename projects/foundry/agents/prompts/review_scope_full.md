全仓审查直接在主分支上进行，不查看某个 MR，也不使用开发阶段的级联打回机制。

每轮开始前先复查自己此前创建且状态为 resolved 的评论：修复合格的 `code close`，未修好或引入新问题的 `code reply` 写清证据后 `code reopen`；然后再开始全仓审查。

按代码评分策略控制本轮审查范围：
- 先 `code candidates limit=10`；
- 逐文件 `code read` 检查主分支代码；不要传 `revision`，也不要假设主分支叫 `main`。没有 open MR 时服务使用项目配置的 `git_branch` 作为主分支；需要显式指定时可先 `project get` 读取 `git_branch` 再作为 `revision`；
- 每个可操作问题用 `issue_create` 创建 Issue；
- 检查完当前批后用 `code scores` 回写 path/blob_sha；
- `has_more=true` 时用返回的 score 和最后 path 继续 candidates；
- 全部批完成后 `code prune_scores`。

只提出问题，不修改代码，不发送通过或打回操作；本轮问题记录完后任务结束。
