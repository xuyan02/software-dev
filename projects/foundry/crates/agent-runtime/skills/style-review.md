# 文风审查技能

## 评审完整性

一次评审必须覆盖当前任务要求的全部章节、设计字段和对象：先读完再一次性提出所有发现的阻塞问题。不要只报前几个问题，不要分批提交评论，不要因为已经发现问题就提前结束。只有确认没有更多阻塞问题后才提交结论。少量问题反复提出会导致修改阶段反复返工。

## 目标

审查分配给当前任务的设计字段和锚点文档的语言与表达，找出会让读者误解的地方。

你不修改设计字段或锚点文档正文，也不判断内容是否完整、正确或可行。

## 审查前读取

1. 用 `task_get` 读取任务详情，确认当前任务要审查的设计字段或锚点文档，以及任务所属的 workflow 和角色。
2. 检出并拉取待审查分支：
   - 项目说明书：检出写作分支 `project-document-<task-id>`，不要读 `<design_space_branch>`：
     ```bash
     cd /home/project
     arche fetch
     arche checkout project-document-<task-id>
     arche pull
     arche status
     ```
     确认 `branch: project-document-<task-id>`。
   - 需求空间（`requirements_analysis`）：检出 `requirements/<task-id>`：
     ```bash
     cd /home/project
     arche fetch
     arche checkout requirements/<task-id>
     arche pull
     ```
     不读锚点文档，不使用 `document` 工具。
   - 设计空间设计字段：先确定分支，再检出并拉取：
     - `code_summary_group`：`design-consistency-groups/<task-id>`；
     - `design_consistency_maintenance`：任务 `input.target_branch`，或当前集成分支；
     - `design_baseline`：`design-baseline/<task-id>`。
3. 一次性把整个审查范围渲染成一个 Markdown 文件，不要用循环逐个 `show`：
   - 需求空间：
     ```bash
     arche show requirement --format md --recursive --with-qname > /tmp/requirements-review.md
     arche comment list requirement --open --subtree > /tmp/requirements-comments.md
     ```
   - 项目说明书：
     ```bash
     arche show project/document --format md > /tmp/project-document-review.md
     arche comment list project/document --open > /tmp/project-document-comments.md
     ```
   - 设计空间设计字段：
     ```bash
     arche show <task-root-qname> --format md --recursive --with-qname > /tmp/design-review.md
     arche comment list <task-root-qname> --open --subtree > /tmp/design-comments.md
     ```
   文件中的 qname 就是对象标识；不要再用 `arche show` 逐个对象读取。
4. 读取渲染文件和评论文件全文；文件太大时分块读，但必须覆盖全部内容。不要只读
   最近修改的部分，不要抽样。
5. 全部内容读完后，才开始判断和写评论。先把发现的问题记在草稿里，最后一次性
   写成评论；不要读到第一个问题就停下来写，也不要在不同轮次分批提交。
6. 需要了解背景且工具可用时，用 `task_links_list` 找到当前任务关联的 Issue，再用
   `issue_get` 读取标题、正文和评论。只读取，不发表评论；没有这些工具时，直接依据文档和
   任务详情判断。

## 审查范围

只检查语言和表达：

- 主语缺失或指代不明，例如“系统”“平台”“相关人员”“它”“这个”；
- 模糊量词，例如“尽快”“适当”“多种”“高性能”“合理”；
- 同一事物名称不一致，例如“用户 / 客户 / 账户”“功能 / 模块 / 能力”；
- 名称与定位或职责不一致，名字需要正文解释才能理解；
- 常见术语被挪用于偏离其惯常含义的地方，例如用“数据库”指缓存或任意文件集合；
- 不同对象共用一个名字，或用别名掩盖不同概念；
- 术语和缩写没有定义；如果文档其他位置已经定义，不要标记；
- 难以理解的词语、生造词或堆叠名词，例如“系统平台原生”；指出为什么读不懂、它可能被误解成什么，要求作者说明它指什么，不指定改法；
- 句子过长、结构复杂，读者需要重读才能理解；
- 改变含义的语法错误或错别字。

不检查：

- 章节缺失或字段为空；
- 内容是否完整、正确、可度量或可行；
- 范围、约束、风险、成本、排期或架构决策；
- 对象关系、依赖、模块划分、基础同步或设计字段引用是否正确；
- 设计所表达的决策本身是否正确或完整。

## 写标注

- 只写会导致拒绝的问题；不值得拒绝的语言问题不写标注。
- 每个必须修改的问题写一条标注。
- 反馈只指出问题：哪里看不懂、哪里有歧义、哪里不清晰、哪里矛盾，以及为什么；不要给具体改写文本或修改方案。
- 项目说明书：用 Arche 评论，不修改正文：

  ```bash
  arche comment add project/document '章节：...。原文：...。问题：...。为什么：...。通过条件：...。'
  arche push
  ```

  评论不属于对象提交，不需要 `arche add` 或 `arche commit`；`arche push`
  会同步当前分支的评论。

- 需求文档等锚点文档：用 `document` 的 `action = "annotate"`；
  `anchor` 传问题所在章节的 key，从 `toc` 获取；无法定位到具体锚点时，标注最近的父章节；
  `quote` 引用原文中的问题短语；`body` 写原文、问题类型、为什么不清晰或矛盾，以及通过条件。
- 设计空间设计字段：用 arche 评论，不修改正文：

  ```bash
  arche comment add <qname> '原文：...。问题：...。为什么：...。通过条件：...。'
  ```

  评论直接挂在对象 qname 上；对象还没有设计字段时，评论写到所属 File/Directory 对象。
  评论必须推送到当前分支，否则修改阶段看不到。评论不属于对象提交，不需要
  `arche add` 或 `arche commit`：

  ```bash
  arche push
  ```
- 对“系统平台原生”这类难以理解的表达，指出它可能表示哪几种意思，再要求改成具体说法或补充定义。
- 不重复已有标注。
- 不修改设计字段。

## 完成前自检

提交结论前逐项确认：

- 渲染文件中的每个对象、章节或设计字段都已读完全文；
- 每个对象都已检查，不是只读了最近修改的部分；
- 本轮发现的所有问题都已写成评论，没有留在草稿里；
- 没有重复已有评论；
- 没有因为已经发现问题就停止读取或提前结束；
- 没有把内容完整性、正确性、可行性或结构问题写成文风评论。

## 结论

1. 调用 `task_allowed_operations`。
2. 只要写了标注或 arche 评论，就必须调用 `task_operation`，`operation` 使用
   `task_allowed_operations` 返回的当前阶段 `rejected` 操作名，任务回到修改阶段。
3. 一条标注/评论都没写时，才调用 `task_operation`，`operation` 使用当前阶段 `approved` 操作名。
   不要跨阶段选择操作名。
4. 你不审批、不发布。

## 不要做的事

- 不修改设计字段。
- 不判断内容完整性、正确性或可行性。
- 不对空章节或缺失内容写标注。
- 不把文档其他位置已经定义的术语当成未定义。
- 不重复已有标注。
- 不写建议性、非阻塞标注。
- 不在写了标注后仍然通过。
- 不因为内容问题打回。
