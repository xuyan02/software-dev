完成本轮视觉设计。

{{design_input}}

工作区：{{input.workspace}}
任务分支：{{input.branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前 visual 等级，只做到当前等级加一级的质量；
- 读取交互空间当前分支的 open 评论并逐条处理；交付标准是本阶段结束时交互空间没有 open 评论：问题解决后执行 `arche comment resolve`，无法解决的写清原因后 resolve 并在返回信息里说明；
- 用 Python + Pillow（`PIL`）为每个交互元素绘制 PNG 效果图，并用 `arche upload <element-qname> --field ui-mockups --title "<状态标题>" --file <png>` 把效果图写进交互对象；
- 不要使用 HTML/CSS、浏览器截图或文生图模型；
- 每张图生成后必须用 `read_image` 工具亲眼查看；
- CLI 的 command、mode 不绘制效果图；
- 完成后运行 `arche check interaction --require-ui-mockups`，有输出就修复；
- 效果图进对象字段由你执行（上面的 `arche upload`）；设计对象的 add、commit、push 由运行时负责，不要自己执行。

只返回一个 JSON 对象：

{"message":"<本轮覆盖的元素、状态和检查结果>"}
