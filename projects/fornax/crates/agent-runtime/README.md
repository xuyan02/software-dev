# fornax-agent-runtime

Fornax 当前工作流使用的 Agent 运行时。图执行、模型协议、Provider 和 LLM 工具循环由 `graph-lang` 提供；Fornax 保留 Agent 定义、提示词、工具和业务集成。

## 结构

```text
AgentRuntime
  ├─ graph-lang Agent/Graph     一次 Run = agents/<workflow>/<role>.graph
  ├─ graph-lang ModelGateway    OpenAI 兼容模型
  ├─ Fornax ToolRegistry       Fornax 自己定义的工具契约
  └─ ContextBundle              显式上下文，渲染进用户消息
```

`AgentRuntime::run` 直接在调用方的单线程运行时（`LocalSet`）上 await 图，不阻塞线程、不迁移线程，返回 `RunResult { final_message }`；执行契约只在 `src/runtime.rs` 的 `AgentRuntime::run` 文档里写一份。模型返回工具调用时，由 graph-lang 执行工具并把结果继续送回模型，直到模型给出最终答案。

## 工具

工具契约定义在 `src/tool.rs`，由 graph-lang 的运行时适配。agentd 的 `build_tools` 给每个 agent 注册同一套
已实现的工具；只有依赖胶囊的工具随角色图声明的胶囊注册：`shell` 与 `read_image` 跟随 `capsule shell`，
四个 `service_*` 跟随 `capsule shell` 或 `capsule service`。`AgentDefinition.tools`
只被记录下来，不参与过滤，也不是权限边界 —— 限定一个 agent 调用哪些工具的是它的角色提示词。

`graph_runtime::tools_for_graph` 把 Fornax 工具适配成 graph-lang 的工具。适配只发生在这里，
其他模块只依赖 `src/tool.rs` 的契约。

## 图

每个角色一个图文件，位于 `projects/fornax/agents/`，由 `FORNAX_AGENT_DIR` 指定根目录。
图通过 `ctx.state.system_prompt` 接收 Agent 定义里的系统提示词；除上面说明工具注册规则之外，
运行时配置（模型、密钥环境变量、技能、启用状态）仍由 AgentDefinition 提供。
