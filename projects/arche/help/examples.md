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

示例：建立需求设计

  arche init
  arche create requirement-user --name warehouse-admin --display-name "张三" \
    --occupation "仓管员" --priority core \
    --situation "负责仓库日常收货。" --need "希望快速完成收货登记。"
  arche create requirement-system --name warehouse --display-name "仓库管理系统" \
    --position "仓库管理平台" --app-form "Web 应用" \
    --user requirement/user/warehouse-admin
  arche create requirement-module --name inbound --parent requirement/system/warehouse \
    --display-name "入库管理" --position "围绕入库概念，完成收货到上架的管理"
  arche create requirement-function --name receive --parent \
    requirement/system/warehouse/inbound --display-name "收货" --type operation \
    --position "登记收到的货物" --output "收货是否成功" --effect "产生一条收货单"

故事正文是段落列表，用 `--json` 写入 story.json：

  {
    "protagonist": "requirement/user/warehouse-admin",
    "functions": ["requirement/system/warehouse/inbound/receive"],
    "fields": {
      "narrative": {
        "type": "DocumentParagraphList",
        "items": [
          {"type": "DocumentText",
           "content": [{"type": "text", "text": "张三用“收货”登记到货，确认后看到收货单。"}]}
        ]
      },
      "requirement": ["满足张三快速完成收货登记的需求。"]
    }
  }

  arche create requirement-story --name receive-goods --display-name "收货" \
    --json story.json
  arche update requirement/user/warehouse-admin --story requirement/story/receive-goods
  arche add -A
  arche commit -m "requirement design"
  arche check requirement

这段脚本跑完 `arche check requirement` 通过。

示例：写文档字段

文档字段统一用 `arche update <qname> --json <file|->` 写入。例如：

  {
    "fields": {
      "responsibilities": ["签发令牌"],
      "usage": [
        {"type": "topic", "title": "登录流程", "body": []},
        {"type": "topic", "title": "签名示例", "body": ["let token = login(user, pass);"]}
      ]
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
