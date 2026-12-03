创建技术对象：

  arche create technical-system --name <name>
  arche create technical-module --name <name> --parent <system>
  arche create technical-layer --name <name> --parent <system|module>
  arche create technical-namespace --name <name> --parent technical
  arche create technical-class --name <name> --namespace <namespace>
  arche create technical-struct --name <name> --namespace <namespace>
  arche create technical-enum --name <name> --namespace <namespace>
  arche create technical-interface --name <name> --namespace <namespace>
  arche create technical-mixin --name <name> --namespace <namespace>
  arche create technical-function --name <name> --namespace <namespace>
  arche create technical-method --parent <type> --prototype "<name>(<types>) -> <return>"
  arche create technical-part --name <name> --parent <type> --source <path:start-end>

修改技术对象：

  arche update <qname> [与 create 相同的字段参数]
  arche update <qname> --namespace <namespace> --file <file> --module <module>
  arche update <qname> --source <path:start-end>

`--parent` 和 `--prototype` 是对象身份的一部分，不能通过 update 修改，需要按新值
重新创建对象。文档字段用 `arche update <qname> --json <file|->` 写入。

`fields` 中的列表字段是内联数据：普通列表直接写字符串数组，topic 列表写
`{title, body}` 数组。文档正文仍使用 DocumentText、DocumentParagraphList、
DocumentCode、DocumentMermaid、DocumentHtml 等对象块。例如：

  {
    "fields": {
      "position": {
        "type": "DocumentText",
        "content": [{"type": "text", "text": "一句话定位"}]
      },
      "responsibilities": ["签发令牌", "校验过期时间"],
      "usage": [
        {"type": "topic", "title": "登录流程", "body": ["客户端提交用户名和密码。"]}
      ]
    }
  }

注意：usage/design_points/ui_mockups 是内联 topic 列表；不要再用
DocumentParagraphList 包一层。
