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

PROJECT_DIR="projects/$NAME"
CRATE_DIR="$PROJECT_DIR/crates/$NAME"
DEST="$ROOT/$CRATE_DIR"
# The project directory is the unit that must not exist yet: `projects/` already
# holds a directory with no Cargo.toml in it (`code-reader-agent`, which is a
# design document), and the package-name check above cannot see it. Creating a
# crate inside it would give the repository a project whose crate lives inside
# another project, and the rollback below deletes the whole directory.
if [[ -e "$ROOT/$PROJECT_DIR" ]]; then
  echo "error: $ROOT/$PROJECT_DIR already exists; pick another name" >&2
  exit 1
fi

mkdir -p "$ROOT/projects/$NAME/crates"
cp -R "$ROOT/shared/templates/rust-service" "$DEST"
# Rewriting the placeholder is where a template change is noticed; it is also
# the only step between "directory copied" and "member inserted", so a failure
# here has to be reported and rolled back like the two steps below - otherwise
# the run leaves a directory no gate covers and the next run refuses to start.
if ! grep -rqZ '__PROJECT__' "$DEST"; then
  echo "error: the template at shared/templates/rust-service has no __PROJECT__ placeholder" >&2
  rm -rf "$ROOT/$PROJECT_DIR"
  exit 1
fi
if ! grep -rlZ '__PROJECT__' "$DEST" | xargs -0 -r sed -i "s/__PROJECT__/$NAME/g"; then
  echo "error: failed to rewrite the __PROJECT__ placeholder under $CRATE_DIR" >&2
  rm -rf "$ROOT/$PROJECT_DIR"
  exit 1
fi

# Cargo forbids nested workspaces, so every Rust crate is a member of the root
# workspace. Insert the new member before the marker line, and check that the
# insertion actually happened: `sed` succeeds even when the marker is gone, and
# a package outside `members` is built and tested by nothing.
CARGO_TOML="$ROOT/Cargo.toml"
MEMBER_MARKER="# new projects: insert member below this line"
if ! grep -qF "$MEMBER_MARKER" "$CARGO_TOML"; then
  echo "error: $CARGO_TOML has no member marker; add \"$CRATE_DIR\" to its members by hand" >&2
  rm -rf "$ROOT/$PROJECT_DIR"
  exit 1
fi
sed -i "/$(printf '%s' "$MEMBER_MARKER" | sed 's/[][\.*^$/]/\\&/g')/i\\    \"$CRATE_DIR\"," "$CARGO_TOML"
if ! grep -qF "\"$CRATE_DIR\"," "$CARGO_TOML"; then
  echo "error: failed to add $CRATE_DIR to the root workspace members" >&2
  rm -rf "$ROOT/$PROJECT_DIR"
  exit 1
fi

echo "created $DEST"
echo "next: register it in docs/projects.md (the single registry; README points there)"
