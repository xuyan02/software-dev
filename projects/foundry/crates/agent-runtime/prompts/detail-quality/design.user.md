完成本轮详细设计。

{{design_input}}

工作区：{{input.workspace}}
任务分支：{{input.branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前 detail 等级，只做到当前等级加一级的质量；
- 按 `arche help design` 和具体对象帮助更新类、接口、函数、数据结构、状态机和错误语义；
- 读取当前分支的 open 评论并处理；
- 完成后运行 `arche structure check` 和 `arche check`，有错误就修复；
- 上传由运行时负责，不要自己执行 add、commit、push。

只返回一个 JSON 对象：

{"message":"<本轮完成内容、修复范围和检查结果>"}
