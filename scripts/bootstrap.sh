#!/usr/bin/env bash
set -euo pipefail

# The repository pins its toolchain in rust-toolchain.toml; a component
# installed for the "active" toolchain would land somewhere else whenever this
# script is invoked from outside the repository, and every repository command
# (which rustup routes to the pinned toolchain) would then fail with
# `'cargo-fmt' is not installed for the toolchain '1.93.1'`.
TOOLCHAIN="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/rust-toolchain.toml")"

echo "==> installing Rust toolchain ${TOOLCHAIN:-1.93.1}"
rustup toolchain install "${TOOLCHAIN:-1.93.1}" --profile minimal
rustup component add --toolchain "${TOOLCHAIN:-1.93.1}" rustfmt clippy

echo "==> installing common cargo tools (best effort)"
cargo install --locked cargo-nextest cargo-deny cargo-audit sqlx-cli || true

echo "==> done"
echo "Run: scripts/check-all.sh (needs cargo-deny above; the workflow editor needs npm)"
