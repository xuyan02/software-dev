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

JSON 的 `fields` 使用 DocumentText、DocumentList、DocumentParagraphList、
DocumentCode、DocumentMermaid、DocumentHtml 等类型。例如：

  {
    "fields": {
      "position": {
        "type": "DocumentText",
        "content": [{"type": "text", "text": "一句话定位"}]
      },
      "responsibilities": {
        "type": "DocumentList",
        "items": [{"type": "text", "text": "职责"}]
      }
    }
  }

注意：usage/design_points 通常是 DocumentParagraphList；块类型用 topic、code、
mermaid 或 html，不要用 DocumentText 代替。
