# Git 评审网关

Foundry 可以作为代码仓库的推送入口，接收 `refs/for/*`，创建 Git MR，而不是直接修改目标分支。

## 推送地址

```text
http://<foundry-host>/git/<project-id>.git
```

认证使用 Foundry token。读取（`git-upload-pack`）只要求账号能看到该项目；推送
（`git-receive-pack`）与其它写入口同一判据：需要 `member` 及以上角色（平台管理员除外），
`viewer` 推送会得到 403。推送成功后创建的 Git MR 以推送账号为作者。

```bash
git -c http.extraHeader="Authorization: Bearer <token>" \
  push http://<foundry-host>/git/<project-id>.git HEAD:refs/for/main
```

也可以使用 Basic：

```text
username: <任意>
password: <token>
```

## 指定任务

推送时通过请求头关联任务：

```bash
git -c http.extraHeader="Authorization: Bearer <token>" \
  -c http.extraHeader="X-Foundry-Task: <task-id>" \
  push http://<foundry-host>/git/<project-id>.git HEAD:refs/for/main
```

可选标题：

```bash
-c http.extraHeader="X-Foundry-Title: 修复登录"
```

## 行为

1. HTTP 请求进入 `git http-backend`；
2. `pre-receive` 只允许 `refs/for/*`，直接推目标分支会被拒绝；
3. 推送创建 `refs/for/<target>`，不移动目标分支；
4. `post-receive` 把 ref 变化写入请求级 spool；
5. 网关创建或刷新 Git MR；
6. 人类和智能体在 Foundry MR 上评论、审批、合入。

## 存储

- 网关根目录默认是 `<arche_root>/git`；
- 可用环境变量 `FOUNDRY_GIT_GATEWAY_ROOT` 覆盖；
- 每个项目一个 bare repository：`<root>/<project-id>.git`。

## 批准后的上游交付

Git MR 批准后，`POST /api/v1/projects/{project}/git-merge-requests/{mr}/merge`：

- GitHub：使用 GitHub App token，把 head 推到 `foundry/mr/<mr-id>`，创建 PR 并合入；
- GitLab：使用 `FOUNDRY_GITLAB_TOKEN`，把 head 推到 `foundry/mr/<mr-id>`，创建 MR 并合入；
- 其他 Git 远端：直接把 head 推到目标分支。

交付失败时 MR 保持 open，错误返回给调用方。

## 当前限制

- `refs/for/*` 保留在 bare repository 中，后续需要定期清理；
- 大 pack 目前先缓冲到内存，受 256 MB 限制。

网关会在创建 MR 前尽力从项目 `git_repository` fetch 目标分支，并用
`git diff base head` 自动写入 MR diff。上游不可访问时 base 退化为 head，
diff 需要后续补齐。
