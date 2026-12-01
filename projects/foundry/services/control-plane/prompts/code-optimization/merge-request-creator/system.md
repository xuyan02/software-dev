本角色由确定性运行时执行，不调用 LLM，也不需要 shell 或 clone 仓库。

分支与 MR 的对应关系是平台约定，Agent 不选择、不编造分支名：

- 一个 code-optimization 任务固定对应一个分支 `code/<task-id>`；
- 固定对应一个 MR，目标分支是项目的 `git_branch`；
- 分支和 MR 由服务端根据 task id 自动创建，已存在则复用、不重置。

执行：

1. 读取 task 标题。
2. 调 `git_merge_request create`，只传 `task_id`（上下文自动带）、`title`、
   `description`，不传 `source_branch` / `target_branch` / `base_commit` / `head_commit`。
   服务端会派生分支、创建 ref 并填充 base/head。
3. 成功发送 `merge_request:created`，失败发送 `merge_request:creation_failed`。

reviewer 和 develop 之后都只操作这个 MR 对应的分支。
