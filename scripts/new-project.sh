#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NAME="${1:-}"

if [[ -z "$NAME" ]]; then
  echo "usage: $0 <project-name>" >&2
  exit 1
fi

# The name is not only a directory: it becomes the package name in Cargo.toml, and cargo
# turns a package name into a crate name by replacing `-` with `_`, that name being an
# identifier the compiler lints. So the check below is "cargo can use this name and the crate
# name it produces passes this repository's lint gate" (`cargo clippy --workspace
# --all-targets --locked -- -D warnings`), not "it looks like kebab-case":
#
# - every dash has a lowercase alphanumeric segment on both sides, so `demo--app` (crate name
#   `demo__app`, `non_snake_case` = warning = error) and `demo-` are refused;
# - it does not start with a digit, which cargo refuses as a package name;
# - it is not a Rust keyword: cargo refuses `self`, `type`, `match` and friends outright
#   ("cannot be used as a package name, it is a Rust keyword").
# Without the two, the script reported success for a project whose very first
# `scripts/check-all.sh` (or CI Lint) failed, pointing at the root Cargo.toml rather than at
# what had just been generated.
if [[ ! "$NAME" =~ ^[a-z][a-z0-9]*(-[a-z0-9]+)*$ ]]; then
  echo "error: name must be kebab-case, without leading/trailing/repeated dashes (got '$NAME')" >&2
  exit 1
fi

case "$NAME" in
  as|break|const|continue|crate|dyn|else|enum|extern|false|fn|for|if|impl|in|let|loop|match|\
  mod|move|mut|pub|ref|return|self|static|struct|super|trait|true|type|unsafe|use|where|\
  while|async|await|abstract|become|box|do|final|macro|override|priv|try|typeof|unsized|\
  virtual|yield)
    echo "error: '$NAME' is a Rust keyword; cargo refuses it as a package name" >&2
    exit 1
    ;;
esac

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
CARGO_LOCK="$ROOT/Cargo.lock"
DENY_LAYERS="$ROOT/deny-layers.toml"
REGISTRY="$ROOT/docs/projects.md"
MEMBER_MARKER="# new projects: insert member below this line"

# Every step below either completes or leaves the repository exactly as it was: the
# directory and every edited file (including `Cargo.lock`, refreshed at the end) are restored
# on any failure, and a `Cargo.lock` this run created is removed again. `set -e` alone used to
# be enough to stop, but not to undo: a `sed` that failed on a read-only or concurrently
# replaced `Cargo.toml` left `projects/<name>` on disk with no member line, and the next run
# refused to start ("already exists") while the gate failed on a member that was not there.
CARGO_BACKUP="$(mktemp)"
CARGO_LOCK_BACKUP="$(mktemp)"
DENY_LAYERS_BACKUP="$(mktemp)"
REGISTRY_BACKUP="$(mktemp)"
# `mktemp` creates the backups empty, so a rollback that copies them before the real content
# was written would replace the edited files with nothing. Each flag records that the backup
# of that one file has been written; the rollback restores only those, and leaves the others
# exactly as they are.
CARGO_BACKED_UP=0
CARGO_LOCK_BACKED_UP=0
CARGO_LOCK_CREATED=0
DENY_LAYERS_BACKED_UP=0
REGISTRY_BACKED_UP=0
cleanup() {
  rm -f "$CARGO_BACKUP" "$CARGO_LOCK_BACKUP" "$DENY_LAYERS_BACKUP" "$REGISTRY_BACKUP"
}
rollback() {
  [[ -d "$ROOT/$PROJECT_DIR" ]] && rm -rf "$ROOT/$PROJECT_DIR"
  if [[ "$CARGO_BACKED_UP" == 1 ]]; then cp "$CARGO_BACKUP" "$CARGO_TOML"; fi
  if [[ "$CARGO_LOCK_BACKED_UP" == 1 ]]; then
    cp "$CARGO_LOCK_BACKUP" "$CARGO_LOCK"
  elif [[ "$CARGO_LOCK_CREATED" == 1 ]]; then
    rm -f "$CARGO_LOCK"
  fi
  if [[ "$DENY_LAYERS_BACKED_UP" == 1 ]]; then cp "$DENY_LAYERS_BACKUP" "$DENY_LAYERS"; fi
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
# A repository that has never been built has no lock to back up; `cargo metadata` below
# creates one, and `CARGO_LOCK_CREATED` lets the rollback delete it again. Backing up the other
# three files is unconditional because they always exist; the rollback restores each one only
# after its backup was written, so a `cp` that failed leaves that file untouched instead of
# replacing it with the still-empty backup.
if [[ -f "$CARGO_LOCK" ]]; then
  cp "$CARGO_LOCK" "$CARGO_LOCK_BACKUP" || fail "cannot back up $CARGO_LOCK"
  CARGO_LOCK_BACKED_UP=1
fi
cp "$DENY_LAYERS" "$DENY_LAYERS_BACKUP" || fail "cannot back up $DENY_LAYERS"
DENY_LAYERS_BACKED_UP=1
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
# here is reported and rolled back like the steps below. The template's
# placeholder is a valid, snake case package name, so nothing else in
# `Cargo.toml` has to be edited here: the generated project inherits the same
# lint policy as every other member with no exemption to strip.
grep -rqZ '__project__' "$DEST" ||
  fail "the template at shared/templates/rust-service has no __project__ placeholder"
grep -rlZ '__project__' "$DEST" | xargs -0 -r sed -i "s/__project__/$NAME/g" ||
  fail "failed to rewrite the __project__ placeholder under $CRATE_DIR"
if grep -rqZ '__project__' "$DEST"; then
  fail "$CRATE_DIR still mentions the __project__ placeholder"
fi

# Cargo forbids nested workspaces, so every Rust crate is a member of the root
# workspace. Insert the new member before the marker line, and check that the
# insertion actually happened: `sed` succeeds even when the marker is gone, and
# a package outside `members` is built and tested by nothing.
sed -i "/$(printf '%s' "$MEMBER_MARKER" | sed 's/[][\.*^$/]/\\&/g')/i\\    \"$CRATE_DIR\"," "$CARGO_TOML" ||
  fail "failed to add $CRATE_DIR to the root workspace members"
grep -qF "\"$CRATE_DIR\"," "$CARGO_TOML" ||
  fail "failed to add $CRATE_DIR to the root workspace members"

# `deny-layers.toml` is the only place the dependency direction of each layer is checked
# (`scripts/check-deny-coverage.sh` reads it, since `cargo-deny` cannot express a per-parent
# ban), so a new member that is missing from a layer's list is a hole in the rule, not a
# warning. Every layer block gets the new package name, which is what makes the file true for
# the new layer too.
awk -v entry="      { name = \"$NAME\" }," '
  { print }
  /deny = \[$/ { print entry }
' "$DENY_LAYERS_BACKUP" > "$DENY_LAYERS" ||
  fail "failed to add $NAME to the deny-layers.toml layer lists"
grep -qF "{ name = \"$NAME\" }" "$DENY_LAYERS" ||
  fail "failed to add $NAME to the deny-layers.toml layer lists"

# The registry is the single list of projects; a project that is not in it can only be found
# by reading the whole repository, and its build unit (root workspace or standalone) is what
# decides which gate covers it.
#
# The row goes at the end of the *project* table, found by its header, and its column count is
# taken from that header. Anchoring on "the last line that starts with a pipe" (what this used
# to do) silently appended to whatever table came last once the file gained a second one, and
# the `grep` that followed could not notice - it only asked whether the string appeared
# anywhere. A hard-coded six-column row has the same failure after the header gains or loses a
# column, which is a change this file has already seen once (the 构建单元 vocabulary).
REGISTRY_HEADER="| 工程 | 路径 | 语言 | 构建单元 | 负责人 | 状态 |"
REGISTRY_ROW="| $NAME | \`$PROJECT_DIR\` | Rust | 根 workspace | TBD | 新建工程，由 \`scripts/new-project.sh\` 生成 |"

# `pipes()` counts the `|` so the row and the header can be compared: awk passes parameters by
# value, so `gsub` there does not touch the caller's string.
registry_content="$(awk -v header="$REGISTRY_HEADER" -v row="$REGISTRY_ROW" '
  function pipes(text,   count) { count = gsub(/\|/, "|", text); return count }
  { lines[NR] = $0 }
  END {
    start = 0
    for (i = 1; i <= NR; i++) {
      if (lines[i] == header) { start = i; break }
    }
    if (start == 0) {
      print "no project table: the header \"" header "\" is not in the registry"
      exit 1
    }
    end = start + 1
    while (end <= NR && lines[end] ~ /^\|/) end++
    end--
    if (pipes(row) - 1 != pipes(header) - 1) {
      print "the row has " (pipes(row) - 1) " columns, the project table has " (pipes(header) - 1)
      exit 1
    }
    for (i = 1; i <= NR; i++) {
      print lines[i]
      if (i == end) print row
    }
  }
' "$REGISTRY_BACKUP")" || fail "cannot add a row to the project table in docs/projects.md: $registry_content"
printf '%s\n' "$registry_content" > "$REGISTRY" || fail "failed to register $NAME in docs/projects.md"

# Verify the row landed *inside* that table and not somewhere else in the file.
awk -v header="$REGISTRY_HEADER" -v row="$REGISTRY_ROW" '
  { lines[NR] = $0 }
  END {
    start = 0
    for (i = 1; i <= NR; i++) {
      if (lines[i] == header) { start = i; break }
    }
    if (start == 0) exit 1
    for (i = start + 1; i <= NR && lines[i] ~ /^\|/; i++) {
      if (lines[i] == row) found = 1
    }
    exit(found ? 0 : 1)
  }
' "$REGISTRY" || fail "failed to register $NAME in docs/projects.md (the row is not in the project table)"

# `Cargo.lock` records every workspace member, so the new member invalidates it, and
# `scripts/check-all.sh` runs `cargo clippy/test --locked`: a stale lock turns the very next
# command this script prints into "the lock file ... needs to be updated but --locked was
# passed", which says nothing about "this is the expected next step of a new project".
# Refreshing it here makes "generate a project, then run the gate" work; the lock is in the
# rollback set above, so a failure in this step leaves no half-written or stale lock behind
# (a pre-existing lock is restored, one this run created is removed).
if [[ ! -f "$CARGO_LOCK" ]]; then CARGO_LOCK_CREATED=1; fi
cargo metadata --format-version 1 --quiet --manifest-path "$CARGO_TOML" > /dev/null ||
  fail "failed to refresh Cargo.lock after adding $CRATE_DIR to the workspace"
# A zero exit is not proof that the new member reached the lock: check the fact this step exists
# for. The member is a path package of the root workspace, so the refreshed lock names it, and
# the `--locked` gate that follows otherwise fails one command later with a message that does not
# point back here.
grep -qF "name = \"$NAME\"" "$CARGO_LOCK" ||
  fail "Cargo.lock was not refreshed after adding $CRATE_DIR to the workspace"

trap cleanup EXIT

echo "created $DEST"
echo "registered    $REGISTRY"
echo "added member  $CRATE_DIR (root Cargo.toml)"
echo "refreshed     Cargo.lock (new workspace member)"
echo "added to      every deny-layers.toml layer list"
echo "next: run scripts/check-all.sh"
