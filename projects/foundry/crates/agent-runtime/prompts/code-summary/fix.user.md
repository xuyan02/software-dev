修改工作项。
当前工作项：kind={{input.kind}}，path={{input.path}}。
需要处理的对象：{{input.sections}}

Review 未通过：这些是 Review 明确指出的阻塞位置。按 `code-summary` 技能 §6 逐个对象读取 open 评论并
修正根因，一条评论真正解决后才 resolve；评论不成立时写说明理由的评论并保留原评论。

输出 JSON：{"ok":true}
只返回这个 JSON 对象。
