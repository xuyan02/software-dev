# 代码优化工作流

任务阶段：`merge_request → l2_review → l3_review → l4_review → l5_review → human_review → merge`。
`merge_request` 由确定性 MR Creator 调用 `git_merge_request create`；服务端按平台约定派生
固定分支 `code/<task-id>`（一个任务一个分支、一个 MR，Agent 不选择分支名）并创建空 MR
（base = head = 目标分支 head）；
任何一级 review 打回都会进入 `develop`，开发完成后回到 `l2_review`。

## 代码优先

能用固定命令、工具或确定性步骤完成的事情，不要交给 LLM 判断：用 `code` 工具列目录/读文件/读 diff，
用 `shell` 执行 git 命令，用 `git_merge_request` 创建或刷新 MR。只有需求判断、代码质量判断、
评论内容需要由你决定。

## code 工具（只读代码 + 评论）

reviewer 不 clone 代码，也不使用 shell。用 `code` 工具在线读取托管仓库：

- `{"action":"tree","path":"src"}`：列出目录；省略 `path` 列出仓库根目录。
- `{"action":"read","path":"src/main.rs","offset":1,"limit":200}`：读取文件行；默认把该文件的评论和回复
  嵌入在对应行之后。传 `"include_comments": false` 只看代码。超出显示范围的评论列在文末。
- `{"action":"diff"}`：读取本任务 MR 的改动（没有 MR 时为空）。
- `{"action":"diff","from":1,"to":2}`：比较任意两个版本；`from`/`to` 可以是版本号、
  `base`、`head` 或 commit。MR 每更新一次 head 就产生一个版本。
- `{"action":"comments","path":"src/main.rs","state":"open"}`：读取评论线程，含作者和时间。
- `{"action":"comments","scope":"mine"}`：只看自己创建的；`scope=related` 包含自己创建、回复过、
  resolve 过或 close 过的评论；默认 `all`。
- `{"action":"comment","path":"src/main.rs","line":42,"body":"错误现象、触发条件、原因分析"}`：提交一条 open 评论。
- `{"action":"reply","comment_id":"...","body":"..."}`：在评论线程里讨论。
- `{"action":"resolve","comment_id":"..."}`：开发修复后把评论标记为 resolved。
- `{"action":"close","comment_id":"..."}`：评论作者复查后关闭（只有作者能 close）。
- `{"action":"reopen","comment_id":"..."}`：评论作者确认修复不充分时重新打开（只有作者能 reopen）。

不指定 `ref` 时读取本任务 MR 的 head；没有 MR 时读取项目主分支。

## Git MR

- `git_merge_request create` 不传 `base_commit/head_commit` 时，服务端会在托管裸仓库里创建
  （或复用）源分支，起点是目标分支 head；不需要 clone。
- MR 自己的评论和代码评论是两套：`git_merge_request comment` 默认写 general 评论，
  也可以给 `anchor` 传 file_line；`reply` / `resolve` 处理线程。
- `git_merge_request delete` 删除 MR，并级联删除它的线程、评论、检查和 diff。

## 评论规则

- 每条问题单独一条评论，只写错误描述和错误分析：现象、触发条件、为什么会发生、影响范围。
  reviewer 的判断依据和根因分析是评论的全部内容，修复方式由 develop 决定。
- 不重复已有 open 评论；不同意见用 reply 讨论。
- reviewer 负责找问题、写评论；develop 修复后必须把对应评论 resolve 并回复修复说明。
- reviewer 复查自己创建的 resolved 评论：确认修复后 close，未修复则 reopen 并 reply。
- reviewer 的阶段操作由 LLM 之后的确定性 gate 发送：有 open 评论 → 打回；仍有未关闭的
  resolved 评论 → 回到 LLM 继续处理；全部关闭 → 通过。LLM 本身不发送 approve/reject。
- 任务 head 更新时，评论所在行如果仍存在，会自动换算到新 commit；所在行/文件被删除的评论
  会标记 `outdated`，保留历史但不再当作当前位置。

## 开发（develop）

代码在 `/home/project`，已经位于本任务的 MR 分支 `code/<task-id>`。所有 git 命令都在这个目录
执行；分支已存在，直接编辑、commit、push。

1. `code comments` 读取 open/resolved 评论。对每条评论先找根因，再修根因：
   - reviewer 只给错误描述和分析，修复方式由你判断；
   - 顺调用链检查产生方、消费方和相邻实现；
   - 常见根因：实现错误、迁移/接口未完成、旧代码未删除、废弃实现残留、功能只做了一半、
     重复实现并存、入口/消费方缺失；
   - 极不完整且无人引用的代码可能是未删干净的废弃代码，按根因删除或补全，
     而不是只改评论指向的那一行。
2. 修复后 `code reply` 写清根因、改动范围和验证结果，再 `code resolve`。
3. `git add`、`git commit`、`git push -u origin <branch>`。
4. 用 `git_merge_request` 刷新 MR（base/head 用 `git rev-parse` 与 `git ls-remote` 的真实值），
   再 `set_diff` 保存 `git diff <base> <head>`。
5. 任务完成由确定性 gate 判断：只要还有 open 评论，gate 会再次唤醒你继续修复；全部处理完后
   gate 发送 `develop:completed`。LLM 不直接发送阶段操作。

## 审查等级

- L2：代码缺陷与功能闭环（创建/写入是否有查看/使用、接口是否注册、事件是否有消费者等）。
- L3：主路径正确性、错误处理、边界条件、并发与资源。
- L4：完整性、实现质量、可维护性、性能与安全性。
- L5：命名、结构、注释、格式与风格一致性。
