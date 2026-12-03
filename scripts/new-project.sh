#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NAME="${1:-}"

if [[ -z "$NAME" ]]; then
  echo "usage: $0 <project-name>" >&2
  exit 1
fi

if [[ ! "$NAME" =~ ^[a-z][a-z0-9-]*$ ]]; then
  echo "error: name must be kebab-case (got '$NAME')" >&2
  exit 1
fi

# Cargo requires package names to be unique inside one workspace. Most existing
# packages live at projects/<project>/crates/<crate>, so the target path check
# below would not notice `graph-agent` or `arche-core` being reused; cargo would
# then refuse the whole workspace with `two packages named ... in this
# workspace`, far from this script and with a wrong-looking culprit.
if grep -Rqs --include=Cargo.toml -e "^name *= *\"$NAME\"$" "$ROOT/projects" "$ROOT/shared"; then
  echo "error: a package named '$NAME' already exists in the workspace" >&2
  exit 1
fi

CRATE_DIR="projects/$NAME/crates/$NAME"
DEST="$ROOT/$CRATE_DIR"
if [[ -e "$DEST" ]]; then
  echo "error: $DEST already exists" >&2
  exit 1
fi

mkdir -p "$ROOT/projects/$NAME/crates"
cp -R "$ROOT/shared/templates/rust-service" "$DEST"
grep -rlZ '__PROJECT__' "$DEST" | xargs -0 -r sed -i "s/__PROJECT__/$NAME/g"

# Cargo forbids nested workspaces, so every Rust crate is a member of the root
# workspace. Insert the new member before the marker line, and check that the
# insertion actually happened: `sed` succeeds even when the marker is gone, and
# a package outside `members` is built and tested by nothing.
CARGO_TOML="$ROOT/Cargo.toml"
MEMBER_MARKER="# new projects: insert member below this line"
if ! grep -qF "$MEMBER_MARKER" "$CARGO_TOML"; then
  echo "error: $CARGO_TOML has no member marker; add \"$CRATE_DIR\" to its members by hand" >&2
  rm -rf "$ROOT/projects/$NAME"
  exit 1
fi
sed -i "/$(printf '%s' "$MEMBER_MARKER" | sed 's/[][\.*^$/]/\\&/g')/i\\    \"$CRATE_DIR\"," "$CARGO_TOML"
if ! grep -qF "\"$CRATE_DIR\"," "$CARGO_TOML"; then
  echo "error: failed to add $CRATE_DIR to the root workspace members" >&2
  rm -rf "$ROOT/projects/$NAME"
  exit 1
fi

echo "created $DEST"
echo "next: register it in docs/projects.md (the single registry; README points there)"
