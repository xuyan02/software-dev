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

与产物测试有关的工具是 `shell`、`read_image` 与四个服务胶囊工具（`service_start` /
`service_status` / `service_logs` / `service_stop`）。`shell`、`read_image` 只在角色图声明
`capsule shell` 时注册；四个服务胶囊工具在声明 `capsule shell` 或 `capsule service` 时注册。
工具清单里没有它们，说明本角色没有对应胶囊，把最终产物验收记为阻塞并写明原因（不要改成读源码，
也不要用 curl 输出冒充验收证据）。

运行时**没有** `artifact_*`、`browser`、`desktop_*` 工具，调用只会得到 unknown tool。客户端
（CLI 或桌面程序）在本角色胶囊里用 `shell` 后台启动；有服务端时，服务端必须运行在独立服务胶囊。

### 服务胶囊

- `service_start`：在独立胶囊启动服务端，返回 `handle`、容器 hostname/`url`、`log`；服务端必须监听
  `0.0.0.0`，客户端通过返回的 url 访问。`image` 只能填 agentd 配置的镜像，其他名字会被拒绝。
- `service_status` / `service_logs` / `service_stop`：检查进程与日志、停止并删除服务胶囊。
- 不要把服务端塞进自己的胶囊；客户端胶囊与服务胶囊在同一个 Podman 网络上，用容器名即可访问。

### 启动与观察

客户端在本角色胶囊里用 `shell` 后台启动，PID 与日志落到 `/tmp`：

```bash
nohup <客户端启动命令> > /tmp/<名字>.log 2>&1 &
echo $! > /tmp/<名字>.pid
for i in $(seq 1 60); do
  curl -fsS <url>/<健康检查路径> && break
  sleep 2
done
tail -n 100 /tmp/<名字>.log
```

- 停止：`kill "$(cat /tmp/<名字>.pid)"`；确认退出：`kill -0 "$(cat /tmp/<名字>.pid)"`。
- 日志：`tail -n 200 /tmp/<名字>.log`；启动失败时先看日志，再看退出码。
- 服务端日志用 `service_logs` 读取，进程状态用 `service_status` 确认。
- 就绪以真实探测为准（`curl`、端口、进程），不要用 `sleep` 猜。

### 按产物类型操作

- `cli`：`shell` 直接执行真实命令，记录命令、退出码和输出。
- `api`：`service_start` 启动服务端并拿到 `url`，再用 `shell` 发真实 HTTP 请求（`curl`），记录请求、
  状态码和响应体。
- `web`：`service_start` 启动后端，拿到 `url`；若测试计划给出了胶囊内 headless 浏览器的命令行
  （例如 playwright 脚本），用 `shell` 运行它完成 goto/click/fill/press，并把截图写到
  `/home/project/artifacts/screenshots/`，再逐个用 `read_image` 查看。胶囊里没有可用浏览器时，
  把「无法进行可视验收」写成阻塞原因，不要用 curl 输出冒充 UI 证据。
- `desktop`：`service_start` 启动后端；若胶囊提供桌面会话与截图命令（测试计划给出），用 `shell`
  启动客户端并用该命令截图，再用 `read_image` 查看；没有时同样记为阻塞。

### 可用工具

- `shell`：取代码、构建、启动/停止客户端进程、发 HTTP/CLI 请求、检查文件与进程、写截图文件。
- `read_image`：读取胶囊内的 PNG/JPEG 并作为图片返回，必须实际查看。
- `service_*`：在独立服务胶囊启动、检查、读日志、停止服务端（见上）。
- `task_*` / `issue_*` / `project` / `code` / `git_merge_request`：任务、Issue、项目与只读代码通道。
- 没有产物、浏览器、桌面工具。若连 `shell` 都没有，按本节开头记为阻塞。

启动命令、端口、健康检查和用户操作场景来自测试计划/开发记录。测试智能体不猜框架，也不把 `scripts/e2e.sh` 当成测试替代；它直接操作真实产物。

## 工作流程

1. 用上面的 clone/fetch 步骤把目标分支（`git_branch`）取到 `/home/project`，用
   `git -C /home/project rev-parse HEAD` 记录被验收的 commit。
2. 读取测试计划中的启动命令、端口、健康检查和验收场景。
3. 按项目清单构建最终产物（例如 `cargo build --release`、`npm run build` 或测试计划给出的命令）。
4. 启动：
   - 有服务端：用 `service_start` 在独立胶囊启动（监听 0.0.0.0），记下返回的 `url` 与 `log`，用
     `service_status` / `service_logs` 确认就绪且没有启动错误。
   - CLI/客户端：在本角色胶囊里用 `shell` 后台运行产物（`nohup ... &`），记录 PID 与 `/tmp` 下的日志文件，
     用 `tail` 和 `kill -0` 确认就绪。
5. 对每个验收场景真实操作：
   - CLI：用 `shell` 执行真实命令，记录命令、退出码与输出。
   - API：用 `shell` 发真实 HTTP 请求（`curl`），记录请求、状态码与响应。
   - Web：用胶囊内的 headless 浏览器命令行操作页面，把截图写到 `/home/project/artifacts/screenshots/`。
   - Desktop：用胶囊内的截图命令截图（测试计划给出命令）。
6. 查看截图：用 `read_image` 打开第 5 步写下的 PNG/JPEG，检查布局、文案、状态、错误提示、空状态和交互反馈；不要只看 DOM 文本。无法截图时按阻塞记录，不要伪造。
7. 检查服务端和客户端日志；需要时重启服务或客户端。
8. 停止所有进程：用 `service_stop` 停掉服务胶囊，`kill` 掉第 4 步记录的客户端 PID，确认端口与进程已释放。
9. 用 `task_comment` 写测试报告，内容包含：
   - `执行概览：` commit、测试计划来源、服务端胶囊与服务胶囊句柄、客户端启动命令与日志路径、端口。
   - `提交：` 分支、commit、diff 范围。
   - `环境：` 客户端胶囊、服务胶囊、工作区、端口和工具版本。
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
- 截图是证据：关键页面、错误提示和最终状态都要用 `read_image` 实际查看，并在报告中写清截图路径与对应场景。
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

测试证据写在任务评论里（「工作流程」第 9 步与本节第 3 步），返工同样走任务评论；锚点文档与
`annotations_*` / `content` / `toc` / `validate` 工具已经移除（见
`migrations/0067_drop_anchor_documents.sql`、`0068_strip_document_review_links.sql`）。

1. `task_get` 读取打回原因，`task_history` 读取本轮的评审意见与已有证据。
2. 按打回原因补跑、补截图或补齐缺失的环境/commit 信息。
3. 用 `task_comment` 追加一条新证据评论：写明本次 commit、执行命令、退出码、关键输出，以及针对每条
   打回意见的结论。
4. 全部补齐后再提交阶段操作；未补齐的项要写明原因和影响。
