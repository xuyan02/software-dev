#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Workspaces that are deliberately not members of the root workspace: each one
# carries `[workspace]` in its own Cargo.toml (see docs/projects.md). Because
# `--workspace` below never reaches them, their fmt/clippy/test and their `cargo
# deny check` have to be run here explicitly, or nothing in any gate would look
# at them. Of the policies that check reads, only `licenses` and `advisories` can
# fail this step - `multiple-versions` is `warn` in `deny.toml`, so it is
# reported but is not a failure condition. Dependency direction is deliberately
# not checked for them: `deny-layers.toml` names the root workspace's members
# only, and these two are not members. Every directory listed here must carry a
# `[workspace]` of its own; a member crate does not belong in this list (the root
# `--workspace` above already covers it, and `cargo` would climb up to the root
# workspace and re-run everything).
STANDALONE=(
  projects/foundry/capsules/android-capsule
  projects/foundry/capsules/browser-capsule
)

# A dependency change is a two-file change: the manifest and `Cargo.lock`. `--locked`
# makes cargo fail instead of silently rewriting the lock during a gate run, so a member
# that gains a dependency without the regenerated lock fails here rather than being
# "fixed" by CI and forgotten. `cargo fmt` does not resolve dependencies and takes no
# such flag.
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
# deny.toml (`licenses`, `advisories`, `multiple-versions`) and deny-layers.toml
# (dependency direction) are policy, not documentation: they only hold if a gate
# reads them. The layer rule and why it lives in its own file are described in
# `deny-layers.toml`; the check below fails while that declaration and the dependency
# graph it reads from the member manifests disagree (a missing entry, an entry for a
# member the layer can reach, a layer naming itself). It cannot tell a legitimate
# direction change from a violation, so a direction change has to edit the
# declaration, and the review decides there. Which manifest shapes its reader follows
# is enumerated in its own header, and the self-test pins one fixture per shape it
# covers, so a hole in one of those shapes fails here instead of leaving the lists
# green; that header also lists what the two scripts need.
scripts/check-deny-coverage-selftest.sh
scripts/check-deny-coverage.sh
# `scripts/check-deny.sh`, not `cargo deny check`: the advisory database is a snapshot in
# `.cache/cargo-deny` (declared by `[advisories] db-path` in `deny.toml`), and the wrapper
# fetches it only when it is missing and checks with `--offline`, so this step's verdict
# depends on the tree rather than on GitHub being reachable. Its failure output separates
# "advisory database unavailable" (exit 3) from a policy failure (cargo-deny's own error).
scripts/check-deny.sh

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
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
    # Same policy as the root: these crates ship, and their dependency trees
    # are not part of the root lock file, so `cargo deny check` above never
    # looks at them. `licenses` and `advisories` can fail this step; the
    # `multiple-versions` warning is reported, and as in the root run it does not.
    # Same wrapper and same database snapshot as the root run: neither directory
    # has a `deny.toml`, so the root config is passed explicitly and the wrapper
    # resolves the relative `db-path` from the repository root. `--manifest-path`
    # is needed because the wrapper itself cd's to the root.
    "$ROOT/scripts/check-deny.sh" --manifest-path "$ROOT/$dir/Cargo.toml"
  )
done

echo "workspace checked"
echo "the workflow editor is a separate npm package: run"
echo "  npm --prefix projects/foundry/web/workflow-editor ci"
echo "  npm --prefix projects/foundry/web/workflow-editor run build"
echo "  npm --prefix projects/foundry/web/workflow-editor test"
