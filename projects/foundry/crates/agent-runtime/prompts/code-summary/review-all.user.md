检查全部已暂存改动。

按 `code-summary` 技能 §9 执行：需要修改的问题写到对应对象的 open 评论上，`passed=false` 的每个对象
都列进 `sections`。

输出 JSON：{"passed":true|false,"files":[{"path":"...","sections":["<qname>", ...]}],"directories":[{"path":"...","sections":["<qname>", ...]}]}
只返回这个 JSON 对象。
