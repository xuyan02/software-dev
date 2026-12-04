工作区：{{workspace}}
任务分支：{{task_branch}}

所有质量阶段共同的评审要求：

- 只检查你对应的等级标准，假设更低等级已经通过；
- 读取当前分支的 open 评论（`arche {{comment_command}}`），不重复已有 open 评论；
- 只针对本等级写评论，不判断是否打回，是否打回由运行时决定；
- 评论写在当前任务分支上，不修改{{stage_label}}对象；
- 不执行 `arche add`、`arche commit`、`arche push`，上传由运行时负责。

只返回一个 JSON 对象：

{"message":"<本等级检查结论和评论摘要>"}
