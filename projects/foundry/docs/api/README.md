# HTTP / MCP API（MVP）

> 本文描述当前已实现的 MVP API。完整生命周期的目标 API 表面见 [RFC 0008–0019](../rfcs/0008-software-lifecycle-model.md)：产物血缘、基线/变更、辅助系统、需求、架构、实现与验证、发布与运营、Agent 架构、度量、产品组合、知识、治理。实现后逐步回写本文。

Base URL：`http://127.0.0.1:8080`

身份来自登录会话，**不再从请求体读取 `actor`**。REST 与 MCP 使用：

```http
Authorization: Bearer <session-token>
```

Web 控制台使用 `HttpOnly` 的 `foundry_session` Cookie。会话 token 只在登录响应中出现一次。

当前项目由以下顺序决定：

1. `X-Foundry-Project: <uuid>` 请求头；
2. `foundry_project` Cookie；
3. 账户可见的第一个活跃项目。

Issue、需求文档和 MCP 请求如果没有任何可见项目，返回 `400 project_required`。项目边界优先于一切：跨项目读取按 `404 not_found` 处理，不泄露对象是否存在。

> 仍然只支持本机/受信网络：没有 TLS、CSRF token、速率限制。不要把服务暴露到不可信网络。


## 文档结构

本文是 API 契约的索引与跨表面约定（认证、项目边界、错误码）。各表面分别维护：

| 表面 | 文档 | 内容 |
|---|---|---|
| REST v1（JSON） | [rest.md](rest.md) | 账户、项目、Actor、Issue、流程定义、需求与技术设计、设计空间合并请求、Task 与 Task 链接 |
| MCP（JSON-RPC） | [mcp.md](mcp.md) | `POST /mcp` 的协议、工具表与错误语义 |
| 人类控制台（HTML） | [console.md](console.md) | 服务端渲染的页面与表单路由 |

新增一个接口时，先判断它属于哪个表面，再只改对应文件；跨表面共有的约定（认证、项目选择、错误码）只有本文这一份。

## 认证

### 登录

`POST /api/v1/auth/login` → `200 OK`

```json
{ "handle": "admin", "password": "<首次启动时设置的管理员密码>" }
```

```json
{
  "token": "<shown once>",
  "expires_at": "2026-11-09T13:59:14Z",
  "account": {
    "id": "…",
    "handle": "admin",
    "display_name": "Administrator",
    "kind": "human",
    "role": "admin",
    "status": "active",
    "email": null,
    "version": 1,
    "created_at": "…",
    "updated_at": "…"
  }
}
```

密码错误、账户被停用或 handle 不存在统一返回 `401 unauthorized`。token 的 SHA-256 哈希写入 `sessions`；原始 token 不落库。

### 登出

`POST /api/v1/auth/logout` → `204 No Content`。撤销当前 token。

### 当前账户

`GET /api/v1/auth/me` → 当前 `Account`。不要求项目上下文。

## 错误

| HTTP | code | 含义 |
|---|---|---|
| 400 | `project_required` | 账户没有任何可见项目 |
| 400 | — | 请求体或路径不合法 |
| 401 | `unauthorized` | 未登录、token 无效/过期/已撤销，或账户被停用 |
| 403 | `forbidden` | 全局角色、项目角色或策略拒绝该动作 |
| 404 | `not_found` | 对象不存在，或不属于当前项目 |
| 409 | `duplicate` | handle 已存在 |
| 409 | `invalid_transition` | 状态机不允许该转换，或缺少处置证据 |
| 409 | `version_conflict` | `expected_version` 与当前版本不一致 |
| 422 | `validation_failed` | 领域校验失败（如 Bug 创建时缺少 severity） |
| 500 | `internal_error` | 存储或事件后端失败 |

