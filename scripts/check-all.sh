#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Workspaces that are deliberately not members of the root workspace: each one
# carries `[workspace]` in its own Cargo.toml (see docs/projects.md). Because
# `--workspace` below never reaches them, their fmt/clippy/test has to be run
# here explicitly, or their tests would never execute in any gate.
STANDALONE=(
  projects/data-core
  projects/template-core
  projects/foundry/capsules/android-capsule
  projects/foundry/capsules/browser-capsule
)

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# deny.toml (licenses, advisories, dependency directions) is policy, not
# documentation: it only holds if a gate reads it.
cargo deny check

for dir in "${STANDALONE[@]}"; do
  echo "==> $dir"
  (
    cd "$dir"
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
  )
done

echo "workspace checked"
echo "the workflow editor is a separate npm package: run"
echo "  npm --prefix projects/foundry/web/workflow-editor ci"
echo "  npm --prefix projects/foundry/web/workflow-editor run build"
echo "  npm --prefix projects/foundry/web/workflow-editor test"
