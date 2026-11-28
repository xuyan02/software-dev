总结工作项。
当前工作项：kind={{input.kind}}，path={{input.path}}。

如果 kind = "file"：读源码，更新/删除通过 --file 关联该文件的已有 namespace、class、interface、method、function、part、mixin；创建缺失元素，写 --source 和关系；给非 Part 元素写设计字段；给 File 和除 Part 外的每个代码元素写/更新设计字段；File 写文件的设计角色，不写具体行为或实现细节。
如果 kind = "directory"：根据直属子项写目录 position，不枚举子项细节。
设计字段必须通过 arche update --json 写入，不要只返回设计文本；已有字段时更新，没有时创建对象并按规则写字段。
输出 JSON：{"ok":true}
只返回这个 JSON 对象。
