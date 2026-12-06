# 测试报告审查技能

## 评审完整性

一次评审必须覆盖整份测试报告和测试计划：先读完再一次性提出所有发现的阻塞问题。不要只报前几个问题，不要分批提交评论，不要因为已经发现问题就提前结束。只有确认没有更多阻塞问题后才提交结论。少量问题反复提出会导致修复阶段反复返工。

## 目标

审查测试报告评论是否真实、完整、可复核，是否覆盖测试计划，是否足以支撑质量门禁结论。

只审查，不修改文档，不审批或发布。

## 审查前必须读取

1. `task_links_list` 找到当前任务的 Issue。
2. `issue_get` 读取 Issue 正文和全部评论。
3. 用 `project` 工具读取项目信息（git_repository、git_branch、arche_url、arche_branch）。
4. 用 `shell` 把代码取到工作区。运行时不会替你检出代码：`/home/project` 一开始是空的，或留着
   上一个任务的检出。
   - 没有仓库：`git clone <git_repository> /home/project`；
   - 已有仓库：`git -C /home/project fetch --all --prune` 后
     `git -C /home/project checkout --force <报告里的 commit>`；
   - 报告里的 commit 必须能在 `/home/project` 里查到（`git -C /home/project cat-file -e <commit>`）。
     取不到这个提交就是「无法复核」，按阻塞问题写评论，不要凭旧工作区下结论。
5. Arche 工作区按 `arche help` 取：已有则 `arche pull`，没有则 `arche clone <arche_url> /home/project`；
   用 `arche show` / `arche search --kind requirement-*` 读取需求，用 `arche ls` / `arche show`
   读取技术设计对象。
6. 读取 Issue 和任务评论中的测试计划、开发记录、测试报告和已有评审意见。
7. `task_allowed_operations` 确认当前允许的操作。
8. 用 `shell` 在工作区核对代码与产物：`git show <commit>` / `git diff <base> <head>` 读改动，
   `ls` / `cat` 读报告与日志，按测试计划里的命令重跑关键用例（`cargo test`、`npm test`、脚本等）。
   报告里的 commit、命令、退出码和输出都要能在工作区里复核。

你不修改代码或文档。

## 审查方法

### 1. 运行绑定

- 每次运行是否绑定 commit、环境、配置和工具版本？
- commit 是否与工作区当前提交和开发记录一致？
- 环境是否与测试计划一致？

### 2. 覆盖

- 测试计划中的用例是否都有结果或明确未执行原因？
- 关键需求、失败路径、边界和权限是否有结果？
- 是否有用例只跑了正常路径？

### 3. 结果与证据

- 每条用例结果是否有实际命令和真实输出？
- 用 `shell` 重跑关键用例，结果是否与报告一致？
- 失败、跳过、flaky 是否如实记录并关联缺陷？
- 覆盖率是否有报告来源？
- 是否只写“通过”而没有证据？

### 4. 门禁与结论

- 质量门禁结论是否与结果一致？
- 失败是否阻塞或有批准的豁免？
- 是否把实现者自测当成独立验证？
- 是否有高风险失败被忽略？

## 逻辑推演

- 按 commit 回溯：这个结果对应哪次构建和变更集？
- 按计划走一遍：每个用例的结果在哪里？失败原因是什么？
- 按门禁走一遍：哪些通过、哪些失败、哪些豁免，结论是否成立？

## 输出

用 `task_comment` 写评审意见：

- `引用`：引用测试报告原文。
- `问题`：具体缺陷、规则依据和通过条件；只指出问题，不给修改方案。

只写必须修改的问题；只要写了评审意见，就必须拒绝。

提交结论：

- 写了评审意见：调用 `task_allowed_operations`，再用返回的 reject 操作调用 `task_operation`。
- 没有评审意见：用返回的 approve 操作调用 `task_operation`。

## 不要做的事

- 不修改文档。
- 不审查需求、设计或代码本身。
- 不写建议性、非阻塞评审意见。
- 不在写了评审意见后仍然通过。
- 不审批、不发布。
