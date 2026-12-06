# 工程清单

仓库的工程只有一个登记处：这份文件。根 `README.md` 的工程索引指向这里，
`scripts/new-project.sh` 与 `docs/conventions.md` 也要求新工程登记在这一份清单里。

| 工程 | 路径 | 语言 | 构建单元 | 负责人 | 状态 |
|---|---|---|---|---|---|
| foundry | `projects/foundry` | Rust | 根 workspace | TBD | MVP 纵向切片可运行；完整生命周期设计见 RFC 0008–0020（多为设计稿，见 `projects/foundry/docs/rfcs/README.md` 的状态列） |
| foundry/capsules/linux-capsule | `projects/foundry/capsules/linux-capsule` | Rust | 根 workspace | TBD | 容器胶囊（desktop/headless、files/setup 注入）已实现，`projects/foundry/capsules/linux-capsule/install.sh` 构建镜像 |
| foundry/capsules/android-capsule | `projects/foundry/capsules/android-capsule` | Rust | 独立 workspace | TBD | Android 模拟器胶囊；`[workspace]` 自成一格，由 `scripts/check-all.sh`（CI 的 `check` 作业就是它）校验 |
| foundry/capsules/browser-capsule | `projects/foundry/capsules/browser-capsule` | Rust | 独立 workspace | TBD | CDP 浏览器胶囊；`[workspace]` 自成一格，同上 |
| arche（`arche`；旧名 `ds`，不再构建） | `projects/arche` | Rust | 根 workspace | TBD | 对象模型、loose store、pack、分支/工作状态、HTTP/SSH 远端同步、clone 租约与维护已实现；**不解析源码 AST**（`source sync` 只维护 `TechnicalDirectory`/`TechnicalFile`，见 `projects/arche/help/source.md`），见 `projects/arche/docs/design.md` |
| graph-lang | `projects/graph-lang` | Rust | 根 workspace | TBD | 节点图描述语言、运行时、LLM 工具循环与 OpenAI 兼容 provider |
| data-core | `projects/data-core` | Rust | 根 workspace | TBD | 值/路径/JSON 基础类型库，带 `projects/data-core/tests/value.rs`；随根 `cargo test --workspace` 一起跑 |
| template-core | `projects/template-core` | Rust | 根 workspace | TBD | 模板渲染库（`{{ }}` 表达式），带 `projects/template-core/tests/template.rs`；同上 |
| code-reader-agent | `projects/code-reader-agent` | 文档 | — | TBD | 只有 `projects/code-reader-agent/docs/design.md`（已归档草案，能力由 Foundry 的 code summary 实现） |

状态一列中的路径相对仓库根目录，与「路径」列指向同一套位置。

新增工程后在 `scripts/new-project.sh` 创建，并在这里登记。「构建单元」列说明该工程是否属于根
workspace：默认是「根 workspace」，随 `cargo test --workspace` 一起被门禁覆盖。只有确实不能并进
根 workspace 的工程才登记为「独立 workspace」（它们在自己的 `Cargo.toml` 里带 `[workspace]`），
这些工程不会被根 `cargo test --workspace` 覆盖，必须列在 `scripts/check-all.sh` 的 `STANDALONE` 里
（CI 的 `check` 作业执行的就是这个脚本，没有第二份清单），否则它们的测试、lint 与许可证检查不会在
任何环节执行。
当前只有两个 capsule 属于这一类。

登记为「根 workspace」还有第二步，可以逐项核对：新成员必须在 `deny-layers.toml` 的**每一层**
`deny` 名单里点名（`foundry-domain`、`foundry-app`、`arche-core` 三层各一条 `{ name = "<包名>" }`），
否则 `scripts/check-deny-coverage.sh`（同一道门禁）会报 `layer <层> has no entry for workspace member
<包名>` 并以非 0 退出。原因与做法见 `deny-layers.toml` 的头注释：每层要对每个看不到的成员作出取舍，
漏一个就是依赖方向规则里的一个洞。`scripts/new-project.sh` 在生成工程时自动写入这些条目，手工加成员
时要么照做，要么用 `cargo xtask check` / `scripts/check-all.sh` 复核（`deny-layers.toml` 现有三层的
名单里都能看到 `graph-lang`、`template-core` 这些后加成员，可直接对照）。
