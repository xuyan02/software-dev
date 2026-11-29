完成本轮交互设计。

{{design_input}}

工作区：{{input.workspace}}
任务分支：{{input.branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前交互质量等级，只做到当前等级加一级的质量；
- 读取当前分支的 open 评论并处理，先分析根因再修改对象；
- 按 `arche help interaction` 及各具体类型帮助更新交互空间；
- 完成后运行 `arche check interaction`，有输出就修复；
- 上传由运行时负责，不要自己执行 add、commit、push。

只返回一个 JSON 对象：

{"message":"<本轮完成内容、修复范围和检查结果>"}
