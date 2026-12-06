# 代码阅读 Agent（已归档草案）

> **状态：归档，不再维护。**
>
> 这份草案描述的能力已经以另一套形态实现，本文的实现细节不再与代码同步：
>
> - 设计对象、版本与评审：`projects/arche/docs/design.md`；
> - 「拉取源码 → 逐文件阅读并产出总结 → 写入设计空间」这条链路：Fornax 的 code summary 工作流
>   （技能说明 `projects/fornax/crates/agent-runtime/skills/code-summary.md`、任务定义
>   `projects/fornax/crates/domain/src/task/definitions/code_summary_group.json`；该组工作流已在
>   `projects/fornax/docs/domain/builtin-workflows.md` 中标记为「已停用」）；
> - 内置的生命周期流程（谁在什么时候总结、评审、合入）：`projects/fornax/docs/domain/builtin-workflows.md`。
>
> `projects/code-reader-agent/` 下没有 `Cargo.toml`、没有 `src/`，也没有任何入口能运行本文描述的东西。
> 因此本文**不再按现行接口修订**：`graph-agent`、`linux-capsule`、Arche 的接口变化不会再回写到下面。
>
> 保留这份文件只为一件事：记录这条能力最初的设计取舍（为什么按文件、为什么用设计对象承载总结、
> 哪些问题当时没有答案）。要读「现在是怎么做的」，看上面三处；要改行为，改那里的代码与文档。

- 日期：2026-11-13（归档于 2026-12-04）
- 暂定项目名：`code-reader-agent`
- 当时的相关模块：`graph-agent`、`linux-capsule`

## 当时的结论（仅作历史记录）

- 目标是「把源码仓库读成一份可查询、可评审的设计文档」，而不是生成一段自由文本总结。
- 阅读以**文件**为单位，逐文件产出总结；目录只汇总直属子项。
- 总结写进设计对象（内容寻址、有版本、可评论），而不是写进一个独立的总结服务。
- 抓取（fetch）与阅读分两步：抓取只负责把源码放到工作区，阅读阶段的输入是工作区里的文件。

## 当时未决定的问题（现状如何回答）

| 当时的问题 | 现在的做法 |
|---|---|
| 总结按文件还是按模块 | 按文件工作项逐个总结，目录工作项只写目录 position |
| 总结存哪里 | 设计空间里的对象与字段（`technical/file/<path>` 等），随 commit / push 进入仓库历史 |
| 谁来判断总结是否合格 | Review 阶段按等级写阻塞评论，门禁按 open 评论是否为空判定 |
| 版本键怎么定 | 设计空间的 commit 与 `arche source` 记录的源码提交对齐 |
| 服务端接口要不要独立 | 不独立：读写都走 `arche` CLI（`arche show/create/update/comment`）与现有 REST/MCP |
