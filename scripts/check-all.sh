#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Workspaces that are deliberately not members of the root workspace: each one
# carries `[workspace]` in its own Cargo.toml (see docs/projects.md). Because
# `--workspace` below never reaches them, their fmt/clippy/test and their
# licence/advisory/dependency check has to be run here explicitly, or nothing
# in any gate would look at them. Every directory listed here must carry a
# `[workspace]` of its own; a member crate does not belong in this list (the
# root `--workspace` above already covers it, and `cargo` would climb up to the
# root workspace and re-run everything).
STANDALONE=(
  projects/foundry/capsules/android-capsule
  projects/foundry/capsules/browser-capsule
)

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# deny.toml (licenses, advisories, dependency directions) is policy, not
# documentation: it only holds if a gate reads it. `cargo deny check` cannot see
# a member the file never mentions, so the coverage of the layer lists is
# checked separately. The manifest shapes that check reads (target-specific
# tables, table-form dependencies) are pinned by its self-test first, so a
# parse hole fails here instead of leaving the lists green; the self-test needs
# `bash`, `awk` and the usual coreutils (`mktemp`/`cp`/`mkdir`/`cat`/`rm`).
scripts/check-deny-coverage-selftest.sh
scripts/check-deny-coverage.sh
cargo deny check

# An applied migration is immutable, and that rule only holds if something reads
# it: `sqlx::migrate!` checksums each migration it applied and `store.migrate()`
# runs on the control plane's startup path, so an edited file is a deployed
# service that cannot start - while `cargo test` migrates a fresh database and
# sees nothing. `scripts/check-migrations.sh` compares every file against the
# recorded checksum; adding one is `scripts/check-migrations.sh --add`.
scripts/check-migrations.sh

for dir in "${STANDALONE[@]}"; do
  echo "==> $dir"
  (
    cd "$dir"
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    # Same policy as the root: these crates ship, and their dependency trees
    # are not part of the root lock file, so `cargo deny check` above never
    # looks at them.
    cargo deny check
  )
done

echo "workspace checked"
echo "the workflow editor is a separate npm package: run"
echo "  npm --prefix projects/foundry/web/workflow-editor ci"
echo "  npm --prefix projects/foundry/web/workflow-editor run build"
echo "  npm --prefix projects/foundry/web/workflow-editor test"
