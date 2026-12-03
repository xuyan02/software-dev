概念空间：

  concept/domain        现实概念
  concept/requirement   需求概念
  concept/technical     技术概念

目录：

  arche concept mkdir concept/domain/identity

概念：

  arche concept create concept/domain/identity/agent \
    --name "智能体" \
    --explanation "能够感知环境并采取行动的系统"

字段：

  name            qname 的本地 key，取 qname 的最后一段；不是命令参数
  display_name    展示名称，由 --name 给出，如“智能体”
  explanation     一段解释文本，由 --explanation 给出；只接受一个字符串

目录与概念共用同一个命名空间：同一个 qname 不能既是目录又是概念，
上面的目录是 concept/domain/identity，概念是它下面的 agent。

同一个 key 可以同时存在于三个目录：

  concept/domain/agent
  concept/requirement/agent
  concept/technical/agent

它们是三个独立对象。

定义与判断：

  概念是含义不显然、容易被不同读者理解成不同东西、或不同文档用法不一致的术语。
  正例：智能体能感知环境并采取行动。
  反例：为“数据”“工具”这类日常词建概念，没有定义价值。
  概念写定义、边界和关系，不写实现细节。
