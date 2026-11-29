检查本轮代码变更的质量门槛。

{{review_input}}

当前阶段：{{stage}}
Git MR：{{git_merge_request_id}}

要求：

- 用 `git_merge_request` 工具读取 MR、diff 和已有评论线程：
  - {"action":"get","merge_request_id":"{{git_merge_request_id}}"}
  - {"action":"threads","merge_request_id":"{{git_merge_request_id}}"}
- 只检查你对应的等级标准，假设更低等级已经通过；
- 只针对本等级写评论，不判断是否打回；
- 用 `git_merge_request` 的 `comment` 动作写行级或整体评论；
- 不重复已有 open 评论；
- 不调用 `task_operation`，是否打回由确定性 gate 决定。

只返回一个 JSON 对象：

{"message":"<本等级检查结论和评论摘要>"}
