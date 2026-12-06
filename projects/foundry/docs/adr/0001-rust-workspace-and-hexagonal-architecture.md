# ADR 0001：Rust workspace 与六边形架构

- 状态：Accepted
- 日期：2026-11-02
- 修订：2026-11-29 允许 `domain` 使用 I/O、async 和 Web 框架。
- 修订：2026-12-05 依赖方向改由 `deny-layers.toml` 权威声明，`scripts/check-deny-coverage.sh` 只保证该声明与 workspace 内依赖图一致（改依赖方向必须显式改声明，方向是否合规由评审判定）；`cargo-deny` 的 `[bans]` 只能全 workspace 禁用某个 crate，表达不了「某层不得依赖某包」。

## 背景

Foundry 需要同时提供 HTTP API、MCP 工具、CLI、服务端渲染控制台，并且要在内存、Postgres、Git、策略引擎之间替换实现。领域规则（状态机、审批条件）应能被单元测试直接覆盖；需要外部数据时可以使用注入的端口或直接 I/O。

## 决定

1. 单个 Cargo workspace，按职责拆 crate：
   - `domain`：领域模型。允许使用 I/O、async 和 Web 框架。
   - `app`：用例、端口 trait、错误类型。只依赖 `domain`。
   - `adapters/*`：实现 `app` 定义的端口（内存、Postgres、策略、Git、事件、对象存储）。
   - `api-http` / `api-mcp` / `web` / `cli`：入站适配器。
   - `services/*`：组合根，唯一知道具体适配器的地方。
2. 依赖方向固定为 `domain ← app ← adapters / 入站适配器`，由 `deny-layers.toml` 逐层声明，这份文件是规则的权威声明。`scripts/check-deny-coverage.sh` 保证声明与它从各成员 manifest 读出的 workspace 内依赖图一致（它读哪些 manifest 写法列在脚本头部，`scripts/check-deny-coverage-selftest.sh` 为它覆盖的写法各钉一个 fixture，并在每种写法上验证层漏点名会失败；清单上没有 fixture 的写法未钉住，代价写在脚本头部）：依赖图一变门禁即红，只有显式修改声明才能转绿，所以任何方向改动都要在 diff 里带上策略改动；方向本身是否符合本决策由评审判定（`cargo-deny` 的 `[bans]` 表达不了 per-parent ban）。
3. 领域状态机写在 `domain`，权限判断通过 `app::PolicyEngine` 端口注入。
4. 写操作统一顺序：读取 → 鉴权 → 修改聚合 → 乐观并发保存 → 追加事件。

## 备选方案

- **单体 crate**：编译快，但领域规则会逐渐混入 axum/sqlx 类型，难以测试。否决。
- **微服务**：当前只有一个团队、一个写路径，拆分只会增加分布式事务。等出现独立扩展需求再拆。
- **把策略写进状态机**：会让领域模型依赖角色和项目配置。策略是外部输入，保持独立。

## 后果

- 编译期能阻止大部分架构腐蚀；新增适配器不影响用例。
- 泛型 + trait object 增加少量样板代码；收敛点是 `crates/app/src/ports.rs` 的仓储与用例 trait（`IssueRepository`、`TaskRepository`、`TaskLinkRepository` …）与 `use_cases.rs` 里的 `*UseCases` 门面。需求聚合已随 `0067`/`0069` 迁移退役，需求由 Arche 的 `requirement` 空间承载，因此没有 `RequirementUseCases`。
- `domain` 可以根据规则需要引入运行时库；引入 I/O 后，相关测试需要提供测试替身。
