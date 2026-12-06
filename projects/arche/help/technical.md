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
  arche create technical-part --parent <class> --source <path:start-end>

修改技术对象：

  arche update <qname> [与 create 相同的字段参数]
  arche update <qname> --namespace <namespace> --file <file> --module <module>
  arche update <qname> --source <path:start-end>

`--parent` 和 `--prototype` 是对象身份的一部分，不能通过 update 修改，需要按新值
重新创建对象。TechnicalPart 没有独立名字，qname 形如 `<class>/<random>`，name 由
Arche 生成，不接受 `--name`；创建后从命令输出读取 qname。文档字段用 `arche update <qname> --json <file|->` 写入。

文档字段的序列化形状（内联字符串列表、内联 topic 列表、内联段落列表与文档块）
由 `arche help fields` 定义；本页只给出一个技术对象的写法和示例：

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

各字段用什么形状、`type` 是否可以省略，以 `arche help fields` 为准，本页不再复述。
