# ADR 0002：控制平面形态

- 状态：Accepted
- 日期：2026-11-02

## 背景

目标是让 AI 承担软件工程的大部分执行工作，人类保留观察和关键决策权。可选形态包括：

1. IDE 插件 / 提示词框架；
2. Jira 克隆，增加 AI 字段；
3. 自托管的、API 优先的软件工程控制平面。

前两者都无法成为“所有工程动作的必经入口”。插件只能约束使用插件的智能体；Jira 克隆把 AI 当成一种用户，无法表达证据、租约、工具权限和预算。

## 决定

Foundry 是一个**自托管、API 优先的控制平面**，形态上更接近 GitHub + Kubernetes，而不是 Jira + IDE 插件。

- 人类入口：Web 控制台、CLI、Git。
- 智能体入口：HTTP API、MCP 工具。
- 外部执行面：Git 托管、CI、部署目标、聊天。Foundry 负责授权、记录、验证和阻断。
- 当前部署形态（`deploy/compose`、`deploy/docker`）把模型调用与项目构建都放在控制平面进程内：
  `foundry-agentd` 与 podman 工具链在同一个镜像里，智能体与胶囊由控制平面自己启动
  （`services/agentd`、`services/control-plane/src/supervisor.rs`），模型由
  `OpenAiCompatibleModel` 直连 provider。也就是说「不自己跑模型、不自己执行构建」是目标形态，
  不是今天的实现；改动这条边界需要同时改部署与 `agentd`，不能只按 ADR 假设。
- Git 是文本内容的真相源；Postgres 是运行状态的真相源；事件日志是审计的真相源。

## 三层约束

| 层 | 约束什么 | 机制 |
|---|---|---|
| 流程 | 能不能进入下一状态 | 状态机 + 证据门禁 + 审批 |
| 动作 | 能调用哪些工具、改哪些资源 | 策略引擎 + capability token + 工具网关 + 沙箱 |
| 资源 | 能用多少 | 预算、配额、速率限制、租约超时 |

## 不做什么

- 不做通用聊天工具；聊天是执行面之一。
- 不做代码编辑器；代码在 Git 和 IDE 里。
- 不自建模型推理集群；通过执行面调用。
- 不强制单一 CI；通过 webhook 和证据回传集成。

## 后果

- 智能体不能直接改主干：这一点由 Git 网关与分支规则实现（推送只落到 `refs/for/*`，
  `services/control-plane/src/git_gateway.rs` 的 pre-receive 拒绝其它 ref），而不是「由部署层保证」。
  部署层目前只提供容器与网络，沙箱网络策略与凭据隔离尚未实现：胶囊网络由
  `deploy/docker/capsule-setup.sh` 用 `podman network create` 的默认参数创建，没有出网/入网策略；
  agent 的可推送凭据直接注入胶囊（`deploy/shell/Containerfile` 的 `credential.helper`）。
  这两项要成立，需要具体的部署改动，不能假定已经存在。
- 人类可以在任何时刻看到“谁在做什么、依据是什么、花了多少”。
- 系统必须自己解决多租户、审计、幂等和并发，成本高于做一个看板。
