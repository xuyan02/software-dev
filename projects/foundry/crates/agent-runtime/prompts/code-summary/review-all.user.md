检查全部已暂存改动。需要修改的问题写成 arche comment add <qname> '<问题>'。
输出 JSON：{"passed":true|false,"files":[{"path":"...","sections":["<qname>", ...]}],"directories":[{"path":"...","sections":["<qname>", ...]}]}
只返回这个 JSON 对象。
