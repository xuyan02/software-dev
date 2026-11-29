完成本轮视觉设计。

{{design_input}}

工作区：{{input.workspace}}
任务分支：{{input.branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前 visual 等级，只做到当前等级加一级的质量；
- 读取当前分支的 open 评论并处理；
- 用 Python + Pillow（`PIL`）为每个交互元素绘制并上传 PNG 效果图；
- 不要使用 HTML/CSS、浏览器截图或文生图模型；
- 每张图生成后必须用 `read_image` 工具亲眼查看；
- CLI 的 command、mode 不绘制效果图；
- 完成后运行 `arche check interaction --require-ui-mockups`，有输出就修复；
- 上传由运行时负责，不要自己执行 add、commit、push。

只返回一个 JSON 对象：

{"message":"<本轮覆盖的元素、状态和检查结果>"}
