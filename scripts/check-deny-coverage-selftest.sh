#!/usr/bin/env bash
#
# Self-test for `scripts/check-deny-coverage.sh`.
#
# The check is only worth its exit code if it reads the dependency shapes it claims to read (the
# reader note in `scripts/check-deny-coverage.sh` lists them, and says what a shape outside that
# list costs): it derives the workspace-internal closure from the member manifests, and an edge it
# cannot read is an edge the layer lists are never compared against - the gate stays green while a
# reversed edge passes.
#
# One fixture per shape it covers, each independent, so a failure names the shape that broke
# instead of a link in a chain. The twelve fixtures pin twelve of the shapes the reader follows:
# `plain` writes the edge as `dep.workspace = true`, `target` writes it inside
# `[target.'cfg(unix)'.dependencies]`, `table` writes it as `[dependencies.dep]`, `rename` writes
# it as `dep_alias = { package = "dep", path = "../dep" }`, `multiline-inline` writes the same
# rename with the inline table spanning lines (the array value opens the row and the `package`
# pair arrives on its closing line), `dotted-rename` writes it as `dep_alias.package = "dep"` /
# `dep_alias.path = "../dep"`, `dotted-rename-split` writes those two lines with another
# dependency between them and the alias' other field after it (`filler = "1"`, a name no member
# uses - TOML allows it, and Cargo still reads one dependency named `dep_alias`). A reader that
# printed a dotted alias at the next dependency line read the edge once the `package` field
# arrived, but also read the alias itself as a dependency of its own - and an alias is a local
# name, which a member may just as well be called. This fixture pins that the fields of one alias
# are joined for as long as the table lasts. The three `rename-quoted-*` fixtures write the same
# rename with the `package` key quoted (`"package" = "dep"`) in an inline table, in a table body
# and as a dotted field, `rename-inherited` writes `dep_alias.workspace = true` while the root
# renames `dep_alias` to `dep` under `[workspace.dependencies]`, and `rename-inherited-dotted`
# writes the same inherited edge with a root rename written as dotted keys. This repository writes
# `plain` and `rename-inherited` today; `target`, `table`, a member's own `rename` (all spellings)
# and the dotted root rename are among the shapes the reader supports but no member manifest uses.
# Two shapes it does write today have no fixture here: `[dev-dependencies]` (twelve members
# declare it), and the root's `sqlx` inline table
# whose `features` array spans lines (`multiline-inline` pins the same row-continuation reading
# for a rename). A shape on the reader's list without a fixture is not pinned: a reader change
# for such a shape needs its own case here, or the change can lose that shape silently.
#
# The multiline fixture keeps its newline inside the array on purpose: Cargo rejects a newline
# between two pairs of an inline table (`newlines are unsupported in inline tables`), so that
# spelling is red before any gate reads it and is not a hole this reader has to close. What Cargo
# does accept - and what the root manifest writes for `sqlx` - is an array value spanning lines,
# and the rename pair may then stand on the closing line, after the array. That is the shape this
# fixture pins, and the one a reader that printed the row at its first line would lose.
#
# Each fixture is a four-member workspace whose `app` depends on `dep` and cannot reach `other`
# or `spare`. Every shape is run three times against the same fixture, with only the layer list
# changing, so each run says something about the reader and something about the rule:
#
#   - `app` denies `other` and `spare` and does not name `dep` -> exit 0. The edge was read, and
#     every member the layer cannot reach is named.
#   - `app` also denies `dep`, which it reaches -> exit 1 and `expected_reachable`: the layer list
#     was compared against the edge.
#   - `app` names `other` but omits `spare`, which it cannot reach -> exit 1 and `expected_missing`.
#     This is the missing-entry half of the rule - it is what keeps a reversed edge into the layer
#     reported - so it is pinned too: a check that dropped it would still pass the two runs above.
#
# A reader that loses the shape loses the edge, and the two runs that compare the edge against the
# layer list catch it: the in-step run then fails with `layer app has no entry for workspace member
# dep` (the missing-entry half, exit 1 where it expects 0), and the reachable run has no edge left
# to compare and exits 0 where it expects 1. The missing-entry run still fails on `spare` for its
# own reason, so it cannot tell the two apart. The two expected sentences below are the only copy
# of the check's wording in this file: they are named once and used by every shape, so a wording
# change is one edit here instead of one per case.
#
# The fixtures are temporary directories with hand-written manifests: no dependency is resolved,
# no lock file is read. This script and the check it runs need `bash`, `awk`, `sort`, `mktemp`,
# `mkdir`, `cat`, `rm` and `dirname`; `scripts/check-all.sh` points here instead of repeating a
# list that can drift. The fixtures are removed on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/scripts/check-deny-coverage.sh"

# The two sentences the check prints for the failures pinned below; every shape's case uses them.
expected_reachable="layer app denies dep, which it depends on"
expected_missing="layer app has no entry for workspace member spare"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A four-member workspace: `app` depends on `dep` in the shape named by `$2`, and `other` and
# `spare` are members nothing reaches. The members are listed one per line because the check reads
# them from the `members = [ ... ]` lines. The root renames `dep_alias` to `dep` so the
# `rename-inherited` shape has a rename to inherit.
fixture() {
  local dir="$1" shape="$2"
  mkdir -p "$dir/app" "$dir/dep" "$dir/other" "$dir/spare"
  cat >"$dir/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"

members = [
    "app",
    "dep",
    "other",
    "spare",
]

[workspace.dependencies]
dep = { path = "dep" }
dep_alias = { package = "dep", path = "dep" }
dep_alias_dotted.package = "dep"
dep_alias_dotted.path = "dep"
EOF
  cat >"$dir/dep/Cargo.toml" <<'EOF'
[package]
name = "dep"
version = "0.0.0"
EOF
  cat >"$dir/other/Cargo.toml" <<'EOF'
[package]
name = "other"
version = "0.0.0"
EOF
  cat >"$dir/spare/Cargo.toml" <<'EOF'
[package]
name = "spare"
version = "0.0.0"
EOF
  {
    printf '[package]\nname = "app"\nversion = "0.0.0"\n\n'
    case "$shape" in
      plain) printf '[dependencies]\ndep.workspace = true\n' ;;
      target) printf "[target.'cfg(unix)'.dependencies]\ndep.workspace = true\n" ;;
      table) printf '[dependencies.dep]\nworkspace = true\n' ;;
      rename) printf '[dependencies]\ndep_alias = { package = "dep", path = "../dep" }\n' ;;
      multiline-inline) printf '[dependencies]\ndep_alias = { features = [\n], package = "dep", path = "../dep" }\n' ;;
      dotted-rename) printf '[dependencies]\ndep_alias.package = "dep"\ndep_alias.path = "../dep"\n' ;;
      dotted-rename-split) printf '[dependencies]\ndep_alias.path = "../dep"\nfiller = "1"\ndep_alias.package = "dep"\n' ;;
      rename-quoted-inline) printf '[dependencies]\ndep_alias = { "package" = "dep", path = "../dep" }\n' ;;
      rename-quoted-table) printf '[dependencies.dep_alias]\n"package" = "dep"\npath = "../dep"\n' ;;
      rename-quoted-dotted) printf '[dependencies]\ndep_alias."package" = "dep"\ndep_alias.path = "../dep"\n' ;;
      rename-inherited) printf '[dependencies]\ndep_alias.workspace = true\n' ;;
      rename-inherited-dotted) printf '[dependencies]\ndep_alias_dotted.workspace = true\n' ;;
      *)
        echo "FAIL: unknown shape: $shape" >&2
        return 1
        ;;
    esac
  } >"$dir/app/Cargo.toml"
}

# The layer lists for one run, written in the shape `deny-layers.toml` uses (one layer per line).
# `app` is the only layer and `$2` selects what it denies: `in-step` names both members it cannot
# reach, `other` and `spare`; `reachable` also names `dep`, which it reaches; `missing` names
# `other` but omits `spare`, which it cannot reach.
fixture_deny() {
  local file="$1" mode="$2"
  {
    echo "layers = ["
    echo '  { name = "app", deny = ['
    echo '      { name = "other" },'
    case "$mode" in
      in-step) echo '      { name = "spare" },' ;;
      reachable)
        echo '      { name = "spare" },'
        echo '      { name = "dep" },'
        ;;
      missing) ;;
      *)
        echo "FAIL: unknown deny mode: $mode" >&2
        return 1
        ;;
    esac
    echo '  ] },'
    echo "]"
  } >"$file"
}

# One run of the check against `$1`, expected to exit `$3` and to print `$4` as a substring of its
# output when that is not empty. `$2` is the fixture's deny mode, and `$5` names the case in the
# failure message.
check_case() {
  local dir="$1" mode="$2" want_rc="$3" want_text="$4" label="$5"
  local out rc=0
  fixture_deny "$dir/deny-layers.toml" "$mode"
  out="$("$CHECK" "$dir" 2>&1)" || rc=$?
  if [[ "$rc" -ne "$want_rc" ]]; then
    echo "FAIL: $label: expected exit $want_rc, got $rc" >&2
    printf '%s\n' "$out" >&2
    return 1
  fi
  if [[ -n "$want_text" && "$out" != *"$want_text"* ]]; then
    echo "FAIL: $label: output does not contain: $want_text" >&2
    printf '%s\n' "$out" >&2
    return 1
  fi
  echo "ok: $label"
}

status=0
for shape in plain target table rename multiline-inline dotted-rename \
  dotted-rename-split rename-quoted-inline rename-quoted-table rename-quoted-dotted \
  rename-inherited rename-inherited-dotted; do
  fixture "$tmp/$shape" "$shape"
  check_case "$tmp/$shape" in-step 0 "" \
    "$shape: the edge is read and the layer is in step" || status=1
  check_case "$tmp/$shape" reachable 1 "$expected_reachable" \
    "$shape: naming a member the layer reaches fails" || status=1
  check_case "$tmp/$shape" missing 1 "$expected_missing" \
    "$shape: omitting a member the layer cannot reach fails" || status=1
done

if (( status != 0 )); then
  echo "error: scripts/check-deny-coverage.sh no longer reads the shapes this self-test pins, or no longer fails on a missing entry" >&2
  exit 1
fi

echo "scripts/check-deny-coverage.sh: plain, target-table, table-form and every rename spelling (single-line, multi-line, dotted, split dotted, quoted keys, inherited) are read; a missing entry fails"
