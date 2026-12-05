#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TOOLCHAIN_FILE="$ROOT/rust-toolchain.toml"

# The repository pins its toolchain in rust-toolchain.toml, and that file is the only place
# the version lives: `rustup` routes every cargo command in the repository to it, and CI
# installs it from there too (`rustup show` in `.github/workflows/ci.yml`). A component
# installed for the "active" toolchain would land somewhere else whenever this script is
# invoked from outside the repository, and every repository command would then fail with
# `'cargo-fmt' is not installed for the toolchain '<pinned>'`.
#
# A `sed` that matches nothing still exits 0 under `set -e`, so a renamed file, a
# single-quoted value or a directory toolchain (`path = ...`) used to fall through to a
# hard-coded version below: the components went to that version instead of the pinned one,
# the script printed "installing Rust toolchain 1.93.1" as if it had read the file, and the
# next gate failed with a message that pointed at nothing. Failing here instead names the
# file that could not be read.
if [[ ! -f "$TOOLCHAIN_FILE" ]]; then
  echo "error: $TOOLCHAIN_FILE is missing; it is where the repository pins its toolchain" >&2
  exit 1
fi

TOOLCHAIN="$(sed -n 's/^channel *= *"\(.*\)"[[:space:]]*$/\1/p' "$TOOLCHAIN_FILE" | head -n 1)"

if [[ -z "$TOOLCHAIN" ]]; then
  echo "error: $TOOLCHAIN_FILE declares no 'channel = \"...\"' line; cannot tell which toolchain to install" >&2
  exit 1
fi

echo "==> installing Rust toolchain $TOOLCHAIN (pinned in rust-toolchain.toml)"
rustup toolchain install "$TOOLCHAIN" --profile minimal
rustup component add --toolchain "$TOOLCHAIN" rustfmt clippy

# `scripts/check-deny-coverage.sh` reads `cargo metadata`'s JSON with `python3`: the dependency
# direction rule only holds if the reader sees every legal way to declare the same edge (renames,
# target tables, a rename inherited from `[workspace.dependencies]`), and a hand-written reader
# does not see all of them. Without python3 bootstrap would succeed and the gate would fail in
# the middle of a run, so it is checked here with everything else the gate needs.
if ! command -v python3 >/dev/null 2>&1; then
  echo "error: python3 is required by scripts/check-deny-coverage.sh (part of the gate)" >&2
  echo "       install it (e.g. apt-get install python3) and rerun scripts/bootstrap.sh" >&2
  exit 1
fi

# `cargo deny check` and `scripts/check-deny-coverage.sh` are part of the gate
# (`scripts/check-all.sh` runs both), so cargo-deny is required: a `cargo install` line that
# carries it together with the optional tools and swallows the failure (`... || true`) leaves
# the next command failing with `error: no such command: deny`, long after the cause.
# The version is pinned to the exact release used in `.github/workflows/ci.yml`: `deny.toml` is
# written against the keys of one cargo-deny release (an unknown key is a hard error), so
# installing "latest" here would let the local gate turn red while CI stays green - the
# two-gates problem `scripts/check-all.sh` exists to prevent. Bump this together with the
# workflow and `deny.toml`. `cargo install --version` takes a semver requirement, so the `=`
# below is what makes this an exact version rather than a caret range that would accept a
# newer patch release than the one CI installs.
# The version lives in this one variable: the line below prints it and `cargo install` installs
# it, so a bump cannot update one without the other.
CARGO_DENY_VERSION=0.22.3
echo "==> installing cargo-deny $CARGO_DENY_VERSION (required by scripts/check-all.sh)"
cargo install --locked cargo-deny --version "=$CARGO_DENY_VERSION"

# The rest is convenience, and each one only affects itself: `cargo test` (not nextest),
# `cargo deny check` (which covers advisories) and `just migrate` (sqlx-cli) are what the
# gates call, so a failure here is reported and the script carries on.
for tool in cargo-nextest cargo-audit sqlx-cli; do
  echo "==> installing $tool (optional)"
  if ! cargo install --locked "$tool"; then
    echo "warning: $tool was not installed; the gates in scripts/check-all.sh do not need it" >&2
  fi
done

echo "==> done"
echo "Run: scripts/check-all.sh (the workflow editor needs npm)"
