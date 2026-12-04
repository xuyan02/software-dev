项目：{{project_id}}
源码分支：{{git_branch}}

运行时代码生成的盘点结果（每个列表最多列出前 200 条，完整规模在 counts 里，被截断的列表在 truncated 里说明；需要明细时用 arche ls / arche search --has-design / arche structure list 查询）：
{{inventory}}

上一轮校验问题：
{{input.problems}}

按 baseline 阶段要求完成整个仓库的设计基线，然后返回 {"ok":true}。
