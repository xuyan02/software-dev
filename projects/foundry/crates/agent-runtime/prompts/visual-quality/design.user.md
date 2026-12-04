完成本轮视觉设计。

{{design_input}}

工作区：{{workspace}}
任务分支：{{task_branch}}

要求：

- 用 `project` 工具的 `quality_get` 读取项目当前 visual 等级，只做到当前等级加一级的质量；
- 读取交互空间当前分支的 open 评论并逐条处理；交付标准是本阶段结束时交互空间没有 open 评论：问题解决后执行 `arche comment resolve`，无法解决的写清原因后 resolve 并在返回信息里说明；
- 效果图写到工作区之外：临时 PNG 一律放在 `/tmp/visual-design/<本轮标记>/` 下（`mkdir -p` 建目录），
  **不要写进 {{workspace}}**——上传节点对工作区执行 `arche add -A`，写在工作区里的 PNG 会被一并
  提交进交互空间的 Arche 分支。同上一个元素同一状态只留一张，重画直接覆盖；
- 出图范围要有上界：每个可交互元素至少一张主状态，最多再补一张关键状态（错误、空、加载）；
  列表/表格/树这类一行一格的元素不必逐行绘制。
- 用 Python + Pillow（`PIL`）为每个交互元素绘制 PNG 效果图，并用 `arche upload <element-qname> --field ui-mockups --title "<状态标题>" --file <png>` 把效果图写进交互对象；
- 不要使用 HTML/CSS、浏览器截图或文生图模型；
- 每张图生成后必须用 `read_image` 工具亲眼查看；
- CLI 的 command、mode 不绘制效果图；
- 完成后运行 `arche check interaction --require-ui-mockups`，有输出就修复；
- 效果图进对象字段由你执行（上面的 `arche upload`）；设计对象的 add、commit、push 由运行时负责，不要自己执行。

只返回一个 JSON 对象：

{"message":"<本轮覆盖的元素、状态和检查结果>"}
