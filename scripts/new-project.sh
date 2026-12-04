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

CARGO_TOML="$ROOT/Cargo.toml"
DENY_TOML="$ROOT/deny.toml"
REGISTRY="$ROOT/docs/projects.md"
MEMBER_MARKER="# new projects: insert member below this line"

# Every step below either completes or leaves the repository exactly as it was: the
# directory and both edited files are restored on any failure. `set -e` alone used to be
# enough to stop, but not to undo: a `sed` that failed on a read-only or concurrently
# replaced `Cargo.toml` left `projects/<name>` on disk with no member line, and the next run
# refused to start ("already exists") while the gate failed on a member that was not there.
CARGO_BACKUP="$(mktemp)"
DENY_BACKUP="$(mktemp)"
REGISTRY_BACKUP="$(mktemp)"
# `mktemp` creates the backups empty, so a rollback that copies them before the real content
# was written would replace the three files with nothing. Each flag records that the backup
# of that one file has been written; the rollback restores only those, and leaves the others
# exactly as they are.
CARGO_BACKED_UP=0
DENY_BACKED_UP=0
REGISTRY_BACKED_UP=0
cleanup() {
  rm -f "$CARGO_BACKUP" "$DENY_BACKUP" "$REGISTRY_BACKUP"
}
rollback() {
  [[ -d "$ROOT/$PROJECT_DIR" ]] && rm -rf "$ROOT/$PROJECT_DIR"
  if [[ "$CARGO_BACKED_UP" == 1 ]]; then cp "$CARGO_BACKUP" "$CARGO_TOML"; fi
  if [[ "$DENY_BACKED_UP" == 1 ]]; then cp "$DENY_BACKUP" "$DENY_TOML"; fi
  if [[ "$REGISTRY_BACKED_UP" == 1 ]]; then cp "$REGISTRY_BACKUP" "$REGISTRY"; fi
  cleanup
}
trap rollback EXIT

fail() {
  echo "error: $1" >&2
  exit 1
}

cp "$CARGO_TOML" "$CARGO_BACKUP" || fail "cannot back up $CARGO_TOML"
CARGO_BACKED_UP=1
cp "$DENY_TOML" "$DENY_BACKUP" || fail "cannot back up $DENY_TOML"
DENY_BACKED_UP=1
cp "$REGISTRY" "$REGISTRY_BACKUP" || fail "cannot back up $REGISTRY"
REGISTRY_BACKED_UP=1

if ! grep -qF "$MEMBER_MARKER" "$CARGO_TOML"; then
  fail "$CARGO_TOML has no member marker; add \"$CRATE_DIR\" to its members by hand"
fi

mkdir -p "$ROOT/projects/$NAME/crates" || fail "cannot create $ROOT/projects/$NAME/crates"
cp -R "$ROOT/shared/templates/rust-service" "$DEST" ||
  fail "cannot copy shared/templates/rust-service to $CRATE_DIR"

# Rewriting the placeholder is where a template change is noticed; it is also
# the only step between "directory copied" and "member inserted", so a failure
# here is reported and rolled back like the steps below.
grep -rqZ '__PROJECT__' "$DEST" ||
  fail "the template at shared/templates/rust-service has no __PROJECT__ placeholder"
grep -rlZ '__PROJECT__' "$DEST" | xargs -0 -r sed -i "s/__PROJECT__/$NAME/g" ||
  fail "failed to rewrite the __PROJECT__ placeholder under $CRATE_DIR"

# The template's `[lints.rust] non_snake_case = "allow"` exists for the placeholder package
# name only. Copied into a generated project it silences the lint for the whole crate, while
# every other member keeps it on under `clippy -D warnings`; the crate name is valid by the
# time this point is reached, so the exemption is removed with the placeholder.
sed -i -e '/^# `scripts\/new-project\.sh` deletes this block/,/^non_snake_case *= *"allow"$/d' \
       -e '/^\[lints\.rust\]$/d' "$DEST/Cargo.toml" ||
  fail "failed to drop the template's placeholder lint exemption from $CRATE_DIR/Cargo.toml"
if grep -q 'non_snake_case *= *"allow"' "$DEST/Cargo.toml"; then
  fail "$CRATE_DIR/Cargo.toml still carries non_snake_case = \"allow\" for a renamed package"
fi

# Cargo forbids nested workspaces, so every Rust crate is a member of the root
# workspace. Insert the new member before the marker line, and check that the
# insertion actually happened: `sed` succeeds even when the marker is gone, and
# a package outside `members` is built and tested by nothing.
sed -i "/$(printf '%s' "$MEMBER_MARKER" | sed 's/[][\.*^$/]/\\&/g')/i\\    \"$CRATE_DIR\"," "$CARGO_TOML" ||
  fail "failed to add $CRATE_DIR to the root workspace members"
grep -qF "\"$CRATE_DIR\"," "$CARGO_TOML" ||
  fail "failed to add $CRATE_DIR to the root workspace members"

# `deny.toml` is the only place the dependency direction of each layer is checked, and
# `cargo deny check` cannot report a package its lists never mention - so a new member that
# is missing from a layer's list is a hole in the rule, not a warning. Every layer block gets
# the new package name, which is what makes the file true for the new layer too.
awk -v entry="      { name = \"$NAME\" }," '
  { print }
  /deny = \[$/ { print entry }
' "$DENY_BACKUP" > "$DENY_TOML" || fail "failed to add $NAME to the deny.toml layer lists"
grep -qF "{ name = \"$NAME\" }" "$DENY_TOML" ||
  fail "failed to add $NAME to the deny.toml layer lists"

# The registry is the single list of projects; a project that is not in it can only be found
# by reading the whole repository, and its build unit (root workspace or standalone) is what
# decides which gate covers it.
awk -v row="| $NAME | \`$PROJECT_DIR\` | Rust | 根 workspace | TBD | 新建工程，由 \`scripts/new-project.sh\` 生成 |" '
  { lines[NR] = $0; if ($0 ~ /^\|/) last = NR }
  END {
    for (i = 1; i <= NR; i++) {
      print lines[i]
      if (i == last) print row
    }
  }
' "$REGISTRY_BACKUP" > "$REGISTRY" || fail "failed to register $NAME in docs/projects.md"
grep -qF "| $NAME |" "$REGISTRY" || fail "failed to register $NAME in docs/projects.md"

trap cleanup EXIT

echo "created $DEST"
echo "registered    $REGISTRY"
echo "added member  $CRATE_DIR (root Cargo.toml)"
echo "added to      every deny.toml layer list"
echo "next: run scripts/check-all.sh"
