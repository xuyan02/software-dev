完成本轮需求设计。

任务输入：

{{design_input}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前需求质量等级；
- 只做到当前等级加一级的质量，不追求更高等级；
- 读取当前分支的 open 评论并处理；
- 完成后运行 `arche check requirement`；
- 上传由运行时负责，不要自己执行 add/commit/push。

只返回一个 JSON 对象：

{"message":"<本轮完成内容、修复范围和检查结果>"}
