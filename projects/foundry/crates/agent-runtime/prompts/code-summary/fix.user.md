修改工作项。
当前工作项：kind={{input.kind}}，path={{input.path}}。
需要处理的对象：{{input.sections}}

Review 未通过。请对每个对象运行 arche comment list <qname> --open，只处理 open 评论；这些对象是 Review 明确指出的阻塞位置，不要跳过。
重新读源码、调用方和文档，修正对象、关系或设计字段；完成实际修改后 resolve 评论。
不要假 resolve；评论不成立时写说明理由的评论并保留原评论；不要输出 Review 结论；不要 arche add、arche commit 或 arche push。
输出 JSON：{"ok":true}
只返回这个 JSON 对象。
