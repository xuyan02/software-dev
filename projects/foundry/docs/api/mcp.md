# MCP（JSON-RPC）

> 认证、项目选择与错误码见 [README.md](README.md)。

## 协议

`POST /mcp`，JSON-RPC 2.0。必须携带 Bearer token；项目和权限由该会话决定。支持：

- `initialize`
- `ping`
- `tools/list`
- `tools/call`

工具：

| 工具 | 说明 |
|---|---|
| `create_issue` | 创建议题，参数同 REST（无 `actor`） |
| `get_issue` | `{ "id": "..." }` |
| `list_issues` | `{ "status"?, "kind"?, "source"?, "assignee"?, "text"?, "limit"? }`，返回 `{ "returned", "truncated", "issues" }`：一页最多 `limit`（默认 50，上限 200）条，`truncated` 说明还有匹配的议题 |
| `comment_issue` | `{ "id", "body", "internal"?, "expected_version"? }` |
| `transition_issue` | `{ "id", "to", "resolution"?, "duplicate_of"?, "pool"?, "expected_version"? }` |
| `list_task_links` | `{ "task_id" }`，等价于 `GET /api/v1/tasks/{task_id}/links` |
| `add_task_link` | `{ "task_id", "kind", "relation", "target", "title"? }`，等价于 `POST /api/v1/tasks/{task_id}/links` |
| `remove_task_link` | `{ "task_id", "link_id" }`，等价于 `DELETE /api/v1/tasks/{task_id}/links/{link_id}` |

Task 链接工具与 REST 的 Task 链接接口一一对应；`kind` / `relation` 的取值见下文
[Task 链接](rest.md#task-链接)（`kind`：`issue` / `requirement` / `design` / `adr` / `contract` / `decision` /
`task` / `artifact` / `url`；`relation`：`clarifies` / `implements` / `depends_on` / `references` /
`produces` / `verifies` / `related`）。参数不合法时返回 `isError: true` 与
`unknown task link kind/relation` 之类的文本。

工具只操作当前项目。账号的项目角色不足时，`tools/call` 返回 `isError: true`，错误文本在 `content[0].text`，不产生 JSON-RPC 协议错误。

示例：

```bash
curl -s http://127.0.0.1:8080/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "X-Foundry-Project: $PROJECT" \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

```bash
curl -s http://127.0.0.1:8080/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "X-Foundry-Project: $PROJECT" \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"get_issue",
        "arguments":{"id":"<uuid>"}
      }}'
```

## Workflow 工具
| 工具 | 说明 |
|---|---|
| `list_workflows` | 列出当前账户可见的定义 |
| `get_workflow` | `{ "id": "...", "version"?: 1 }`；带版本时读取不可变版本，否则读取定义 |

MCP 没有 workflow 写工具；定义只能由人类通过 REST 或编辑器修改。
