# LLM node prompts

LLM node prompt text lives here, not in Rust source.

Each file is embedded at compile time with `include_str!` from the owning node module.
Markdown files may contain `PromptTemplate` variables such as `{{input}}` or
`{{arche_workspace}}`; they are rendered by graph-agent.

Directory mapping:

- `arche-upload/`: `ArcheUploadNode` commit LLM node
- `code-summary/`: CodeSummary graph nodes
- `design-baseline/`: design baseline graph nodes
- `requirement-analysis/`: `RequirementAnalysisAgent` analysis node
- `requirement-definition-review/`: `RequirementDefinitionReviewAgent` review node
- `requirement-content-review/`: `RequirementContentReviewAgent` review node
- `requirement-style-review/`: `StyleReviewAgent` review node
- `generic/`: Foundry's generic single-LLM-node runtime
- `project-clarification/`: default project clarification system prompt

Do not add prompt strings to `.rs` files.
