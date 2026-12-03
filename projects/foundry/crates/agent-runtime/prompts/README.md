# LLM node prompts

LLM node prompt text lives here, not in Rust source.

Each file is embedded at compile time with `include_str!` from the owning node module.
Markdown files may contain `PromptTemplate` variables such as `{{input}}` or
`{{arche_workspace}}`; they are rendered by graph-agent.

Directory mapping（每个目录都由下面列出的模块 `include_str!`，并由该模块的 StageSpec/图使用）：

| 目录 | 拥有者 |
|---|---|
| `arche-upload/` | `ArcheUploadNode` 的提交 LLM 节点（`arche_upload.rs`） |
| `code-summary/` | CodeSummary 图节点（`codesummary.rs`） |
| `design-baseline/` | 设计基线图节点（`design_baseline.rs`） |
| `requirement-analysis/` | `RequirementAnalysisAgent`（`requirements_analysis.rs`） |
| `requirement-definition-review/` | `RequirementDefinitionReviewAgent`（`requirement_definition_review.rs`） |
| `requirement-content-review/` | `RequirementContentReviewAgent`（`requirement_content_review.rs`） |
| `requirement-style-review/` | `StyleReviewAgent`（`requirement_style_review.rs`） |
| `requirement-quality/` | 需求质量阶段（`requirement_quality.rs`） |
| `interaction-design/` | 旧交互设计运行模式（`interaction_design.rs` 的 `run_design`；当前 workflow 走 `interaction-quality/`） |
| `interaction-definition-review/` | `InteractionReviewKind::Definition`（`interaction_design.rs` 的 `run_review`） |
| `interaction-content-review/` | `InteractionReviewKind::Content`（同上） |
| `interaction-style-review/` | `InteractionReviewKind::Style`（同上） |
| `interaction-quality/` | 交互质量阶段（`interaction_quality.rs`） |
| `visual-quality/` | 视觉质量阶段（`visual_quality.rs`） |
| `architecture-quality/` | 架构质量阶段（`architecture_quality.rs`） |
| `detail-quality/` | 详细设计质量阶段（`detail_quality.rs`） |
| `code-quality/` | 代码质量阶段（`code_quality.rs`） |
| `generic/` | Foundry 的通用单 LLM 节点运行时 |
| `project-clarification/` | 默认项目澄清系统提示词 |

系统提示词（`system.md`）与用户提示词（`*.user.md`）分开放：用户提示词是 `PromptTemplate`，
由 StageSpec 填入 `review_input` / `workspace` / `branch` 等变量。

Do not add prompt strings to `.rs` files.
