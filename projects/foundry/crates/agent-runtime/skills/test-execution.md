# 测试执行技能

## 目标

在胶囊中启动最终产物，像用户一样操作它，观察日志和截图，并把真实证据与验收结论写入任务评论。

你不运行单元测试和 lint（单测、lint 由实现者和代码验证任务负责），不修改代码、需求或设计，不审批或发布。

但你要按项目的构建清单构建最终产物并启动它：验收的对象是产物，不是源码。构建产物属于本角色的
工作（下面「最终产物测试」第 3 步），构建失败就是本轮无法验收的阻塞原因，不能记为「实现者的
问题」而跳过。

## 输入

每一轮开始前重新读取：

1. `task_links_list` 找到当前任务的 Issue。
2. `issue_get` 读取 Issue 正文和全部评论。
3. 用 `project` 工具读取项目信息（git_repository、git_branch、arche_url、arche_branch、test_capsule）。
4. 用 `shell` 在 Arche 工作区执行 `arche pull`，用 `arche show` / `arche search --kind requirement-*` 读取需求；用 `arche ls` / `arche show` 读取技术设计对象。
5. 读取 Issue 和任务评论中的测试计划、开发记录和已有证据。
6. `task_allowed_operations` 确认当前允许的操作。

## 最终产物测试

工作区固定为 `/home/project`，运行时不会替你检出代码：胶囊里这个目录一开始是空的（或留着上一个任务的
检出），Git 凭据已经由 agentd 配好。用 `project` 工具读 `git_repository` 与 `git_branch`，再按
下面的分支取回代码。`/home/project` 可能已经存在（留着上一个任务的检出），两条入口不能连着执行
——那样必然有一条命令失败，而失败信息与真实状态无关：

```bash
if [ -d /home/project/.git ]; then
  git -C /home/project remote set-url origin <git_repository>
elif [ -z "$(ls -A /home/project 2>/dev/null)" ]; then
  git clone <git_repository> /home/project
else
  echo "/home/project is not a git checkout and is not empty; report this as a blocker" >&2
  exit 1
fi
git -C /home/project fetch --depth=1 origin <git_branch>
git -C /home/project checkout --detach FETCH_HEAD
```

用 `project` 读取 `test_capsule`。不同产物使用不同客户端胶囊；有服务端时，服务端必须运行在独立服务胶囊：

- `cli`：headless shell；用 `artifact_start` 启动本地进程，shell 执行真实命令。
- `api`：headless shell 作为客户端；用 `service_start` 启动服务端胶囊，绑定 0.0.0.0，拿到 url，再用 shell 发真实 HTTP 请求。
- `web`：当前胶囊是浏览器客户端；用 `service_start` 启动后端，拿到 url，用 `browser` 的 goto/click/fill/press 访问该 url，screenshot 截图。不要把服务端和浏览器塞进同一个胶囊。
- `desktop`：当前胶囊是桌面客户端；用 `service_start` 启动后端，`artifact_start` 启动桌面程序，`desktop_screenshot` 截图，`desktop_input` 发送鼠标/键盘事件。

通用工具：
- `service_start`：在独立胶囊启动服务端，返回 host/url/port/日志；服务端必须监听 0.0.0.0。
- `service_status` / `service_logs` / `service_stop`：管理服务胶囊。
- `artifact_start`：在当前胶囊启动本地长驻产物，返回 PID 和日志路径；cwd 默认 `/home/project`。
- `artifact_status` / `artifact_logs` / `artifact_stop`：管理本地产物。
- `shell`：构建产物、发真实 HTTP/CLI 请求、检查文件和进程。
- `browser`：当前浏览器胶囊操作；支持 goto、click、fill、press、wait、text、screenshot。截图会作为图片返回，必须实际查看。
- `desktop_screenshot` / `desktop_input`：桌面胶囊截图和输入。

启动命令、端口、健康检查和用户操作场景来自测试计划/开发记录。测试智能体不猜框架，也不把 `scripts/e2e.sh` 当成测试替代；它直接操作真实产物。

## 工作流程

1. 用上面的 clone/fetch 步骤把目标分支（`git_branch`）取到 `/home/project`，用
   `git -C /home/project rev-parse HEAD` 记录被验收的 commit。
2. 读取测试计划中的启动命令、端口、健康检查和验收场景。
3. 按项目清单构建最终产物（例如 `cargo build --release`、`npm run build` 或测试计划给出的命令）。
4. 按产物类型启动：
   - CLI：用 `artifact_start` 在当前胶囊启动。
   - API/Web/Desktop：先用 `service_start` 在独立服务胶囊启动服务端（监听 0.0.0.0），拿到 `url`；Web 用浏览器客户端访问该 url，Desktop 再在桌面胶囊 `artifact_start` 启动客户端。
   - 用 `service_status` / `service_logs`、`artifact_status` / `artifact_logs` 等待就绪并确认没有启动错误。
5. 对每个验收场景真实操作：
   - Web/UI：用 `browser` 的 goto/click/fill/press 完成用户路径；关键页面和状态调用 screenshot。
   - API/CLI：用 `shell` 发真实请求或执行真实命令，记录响应、退出码。
   - Desktop：用 `desktop_input` 点击/输入，用 `desktop_screenshot` 观察窗口。
6. 查看返回的截图：检查布局、文案、状态、错误提示、空状态和交互反馈；不要只看 DOM 文本。
7. 检查服务端和客户端日志；需要时停止并重启。
8. 用 `service_stop` / `artifact_stop` 停止所有进程和胶囊。
9. 用 `task_comment` 写测试报告，内容包含：
   - `执行概览：` commit、测试计划来源、服务端/客户端启动方式、环境和端口。
   - `提交：` 分支、commit、diff 范围。
   - `环境：` 服务端胶囊、客户端胶囊、端口和工具版本。
   - `结果汇总：` 通过/失败场景。
   - `用例结果：` 每条结果的操作、截图名称、命令或日志摘要。
   - `覆盖率：` 需求覆盖率（哪些需求/验收场景被本轮真实操作覆盖）。行/分支覆盖率来自单测，
     由实现的验证任务负责，本角色不填，也不要为此运行单测。
   - `失败与缺陷：` 失败原因、缺陷编号和影响。
   - `质量门禁与结论：` 是否达到门禁，哪些失败阻塞，哪些已豁免。
10. 用 `task_allowed_operations` 返回的操作名调用 `task_operation`，提交评审。

## 证据规则

- 每次运行必须绑定 commit、启动命令、环境和端口。
- 操作结果必须来自真实请求、真实点击或真实截图，不能只引用单测。
- 截图是证据：关键页面、错误提示和最终状态都要看图，并在报告中写清截图对应的场景。
- 日志异常、控制台错误和启动失败必须如实记录。
- 不能把实现者的自测当成独立验收。
- 无法启动、无法操作或无法观察时，明确记录阻塞原因，不要伪造通过。
- 缺启动命令、端口或测试数据时用 `issue_comment` 提问并结束本轮。

## 检查

- 测试计划中的用户场景是否都在真实产物上操作过？
- 关键页面和状态是否有截图并被实际查看？
- 运行日志是否有异常？
- 启动命令、commit、端口和环境是否记录？
- 质量门禁结论是否与截图和操作结果一致？
- 是否伪造或只写“通过”而没有真实启动/操作/观察？

## 被审查打回后

测试证据写在任务评论里（本技能第 5、58 行），返工同样走任务评论；锚点文档与
`annotations_*` / `content` / `toc` / `validate` 工具已经移除（见
`migrations/0067_drop_anchor_documents.sql`、`0068_strip_document_review_links.sql`）。

1. `task_get` 读取打回原因，`task_history` 读取本轮的评审意见与已有证据。
2. 按打回原因补跑、补截图或补齐缺失的环境/commit 信息。
3. 用 `task_comment` 追加一条新证据评论：写明本次 commit、执行命令、退出码、关键输出，以及针对每条
   打回意见的结论。
4. 全部补齐后再提交阶段操作；未补齐的项要写明原因和影响。
