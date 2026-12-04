工作区：{{workspace}}
任务分支：{{task_branch}}

所有质量阶段共同的交付要求：

- 用 `project` 工具的 `quality_get` 读取项目当前的{{stage_label}}质量等级，只做到当前等级加一级，
  不追求更高等级；
- 读取当前分支的 open 评论并逐条处理（`arche {{comment_command}}`）：先分析根因再修改对象，
  问题解决后执行 `arche comment resolve`；无法解决的写清原因后 resolve，并在返回信息里说明，
  不要留着 open；
- 完成后运行 {{check_commands}}，有输出就修复；
- 上传由运行时负责，不要自己执行 `arche add`、`arche commit`、`arche push`。

只返回一个 JSON 对象：

{"message":"<本轮完成内容、修复范围和检查结果>"}
