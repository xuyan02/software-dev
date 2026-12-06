开发阶段使用级联审查，只看当前任务相关代码和改动代码，不使用代码评分。

每一轮 review 开始时，先在同一个 agent 内完成 verify，再开始本次审查。

先调用一次 `git_merge_request get_for_task` 读取本任务 MR 的 `base_commit` / `head_commit` / `source_branch`；没有 MR 时报告失败，不要改看主分支。

verify：
- 只复查自己此前创建、状态为 resolved 的评论，不审查其他代码，不新增评论；
- 用 `code comments revision=<source_branch> state=resolved scope=mine` 读取；
- 逐条查看评论锚点到当前 MR head 的变化，并阅读相关代码、调用方和消费方（`code read revision=<head_commit>`）；
- 根因已真正消除的用 `code close` 关闭；未修好或引入新问题的，用 `code reply` 写清现象、触发条件和证据，再用 `code reopen` 重新打开。

review：
- 审查对象固定是当前任务 open MR 的 head，不是项目主分支；
- 用 `code diff from=<base_commit> to=<head_commit>` 查看本 MR 的改动；
- 审查当前任务的 MR 分支和 description 范围，不审查其他任务或全仓；
- 只写本任务范围内的评论；范围外问题创建 Issue；
- 用 `code comment` 写评论时 `revision=<source_branch>`（评论按分支作用域，不能传 commit）；
- 不修改代码；
- 不要调用 `task`（action="operation"）：平台根据你自己创建的 open 评论判断是否通过，固定节点会发送通过或打回操作。
