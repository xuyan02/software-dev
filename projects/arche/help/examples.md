示例：建立技术设计

  arche init
  arche create technical-system --name app --position "认证与授权服务。"
  arche create technical-namespace --name core --parent technical
  arche create technical-class --name Login --namespace technical/namespace/core \
    --position "登录入口。"
  arche create technical-method --parent technical/namespace/core/Login \
    --prototype "login(String, String) -> Token"
  arche add -A
  arche commit -m "initial design"

示例：写文档字段

文档字段统一用 `arche update <qname> --json <file|->` 写入。例如：

  {
    "fields": {
      "responsibilities": {
        "type": "DocumentList",
        "items": [{"type": "text", "text": "签发令牌"}]
      },
      "usage": {
        "type": "DocumentParagraphList",
        "items": [
          {"type": "topic", "title": "登录流程", "body": {"items": []}},
          {"type": "code", "language": "rust", "source": "let token = login(user, pass);"}
        ]
      }
    }
  }

  arche update technical/app --json app.json

示例：概念

  arche concept mkdir concept/domain/identity
  arche concept create concept/domain/identity/agent \
    --name "智能体" \
    --explanation "能够感知环境并采取行动的系统。"
  arche concept list

示例：源码

  arche init --source git@example.com:app.git
  arche source fetch
  arche source sync
  arche source changes
  arche add --file src/main.rs
  arche commit -m "sync source files"
