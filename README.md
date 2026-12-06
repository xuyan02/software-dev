# software-dev

多个软件工程的单一仓库。Rust 工程共享根目录的 Cargo workspace：一个 `Cargo.lock`、一个 `target/`、一次 `cargo test` 覆盖全部。

## 工程索引

工程清单只有一个登记处：[docs/projects.md](docs/projects.md)。新建工程由
`scripts/new-project.sh` 生成，脚本与 [docs/conventions.md](docs/conventions.md) 都指向这份清单，
登记处不会再和仓库根分裂成两张表。

- [foundry](projects/foundry/)：AI 原生的软件工程控制平面（MVP 纵向切片可运行；完整生命周期设计见 [RFC 索引](projects/foundry/docs/rfcs/README.md)）
- [arche](projects/arche/)：设计空间仓库（对象、loose store/pack、分支与远端同步）
- [graph-lang](projects/graph-lang/)：节点图描述语言、运行时与 LLM 工具循环
- [data-core](projects/data-core/)、[template-core](projects/template-core/)：根 workspace 上的值与模板库
- [code-reader-agent](projects/code-reader-agent/)：已归档的设计草案（能力由 Foundry 的 code summary 实现）

## 构建

```bash
# 编译整个 workspace
cargo build

# 只编译 foundry 控制平面
cargo build -p foundry-control-plane

# 测试 / 检查
cargo test --workspace --locked
./scripts/check-all.sh
```

产物在仓库根目录的 `target/debug/`，例如 `target/debug/foundry-control-plane`。

## 目录

```
Cargo.toml              # 根 workspace：成员、共享依赖、版本
Cargo.lock
projects/<name>/        # 一个工程的代码、文档、部署与迁移
  crates/               # 库 crate
  services/             # 可执行服务（组合根）
  xtask/
shared/                 # 跨工程模板与 schema（templates/rust-service 是 workspace 成员）
scripts/                # 构建、校验与新建工程脚本
docs/                   # 跨工程约定（含 projects.md：工程登记处）
```

## 约定

- 单一 git 仓库，根目录即构建单元。
- Cargo 不允许嵌套 workspace：Rust crate 都列在根 `Cargo.toml` 的 `members` 中。唯一的例外是
  `docs/projects.md` 里登记为「独立 workspace」的工程（当前只有
  `projects/foundry/capsules/android-capsule` 与 `projects/foundry/capsules/browser-capsule`）：
  它们有自己的 `[workspace]`，由 `scripts/check-all.sh`
  各跑一遍 fmt/clippy/test/deny（CI 的 `check` 作业执行的就是这个脚本），不参与根 workspace 的
  `cargo test --workspace`。
- 每个工程的代码放在 `projects/<name>/`；文档、迁移、部署配置跟随工程。
- 共享依赖版本在根 `[workspace.dependencies]` 中声明，crate 用 `.workspace = true` 继承。
- 新建工程：`scripts/new-project.sh <name>`，脚本会把新 crate 插入根 workspace、把它写进
  `deny-layers.toml` 的每一层依赖列表，并在 `docs/projects.md` 登记一行。

详见 [docs/conventions.md](docs/conventions.md)。
