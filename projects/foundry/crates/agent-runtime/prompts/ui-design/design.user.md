为本轮 UI 设计任务补齐交互元素的效果图。

任务输入：

{{input.task_input}}

要求：

- 只处理交互空间中用户可见的 UI 元素；
- 每个元素至少一张图，多状态元素每个状态一张；
- 每张图上传前先用 read_image 检查；
- 所有图片都上传到对应元素的 ui-mockups 字段；
- 完成后运行 arche check interaction 和 arche structure check。

只返回一个 JSON 对象：

{"message":"<覆盖的元素、状态图和检查结果摘要>"}
