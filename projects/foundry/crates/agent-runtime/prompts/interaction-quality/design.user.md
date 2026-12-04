完成本轮交互设计。

{{design_input}}

工作区：{{workspace}}
任务分支：{{task_branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前交互质量等级，只做到当前等级加一级的质量；
- 读取交互空间当前分支的 open 评论并逐条处理：`arche comment list interaction --subtree --open`
  （本阶段的评论范围就是交互空间，需求空间等其它空间的评论不归本阶段处理）；
- 交付标准是本阶段结束时**交互空间没有 open 评论**：先分析根因再修改对象，问题解决后执行
  `arche comment resolve`；无法解决的写清原因后 resolve，并在返回信息里说明，不要留着 open；
- 按 `arche help interaction` 及各具体类型帮助更新交互空间；
- 完成后运行 `arche check interaction`，有输出就修复；
- 上传由运行时负责，不要自己执行 add、commit、push。

只返回一个 JSON 对象：

{"message":"<本轮完成内容、修复范围和检查结果>"}
