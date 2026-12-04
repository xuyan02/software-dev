检查目录 {{current_item.path}} 的本次总结。

按 `code-summary` 技能 §8 执行：需要修改的问题写到对应对象的 open 评论上，`passed=false` 时把被阻塞
对象的 qname 列进 `sections`。

输出 JSON：{"passed":true|false,"sections":["<qname>", ...]}
只返回这个 JSON 对象。
