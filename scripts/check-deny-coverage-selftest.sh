#!/usr/bin/env bash
#
# Self-test for `scripts/check-deny-coverage.sh`.
#
# The check is only worth its exit code if it reads every dependency shape it claims to read (the
# reader note in `scripts/check-deny-coverage.sh` lists them, and says what a shape outside that
# list costs): it derives the workspace-internal closure from the member manifests, and an edge it
# cannot read is an edge the layer lists are never compared against - the gate stays green while a
# reversed edge passes. Cargo writes the same edge in several shapes (`[dependencies]`,
# `[target.'cfg(unix)'.dependencies]`, `[dependencies.<name>]`, a rename inherited from the root's
# `[workspace.dependencies]`, ...), so each shape is pinned here against a fixture workspace: a
# shape the parser loses breaks the chain, so that link's case below and the covered case both
# fail (the check then reports `has no entry` instead of `denies`).
#
# Both halves of the rule are pinned here: an edge the parser reads must be compared against the
# layer lists (`layer ... denies ...`), and a member a layer cannot reach but does not name must be
# reported (`layer ... has no entry for workspace member ...`) - the check looks at one member at a
# time, so the second half is what makes each member's absence from a list a decision rather than a
# hole.
#
# The fixture is a temporary directory with hand-written manifests: no dependency is resolved,
# no lock file is read. This script itself runs only `bash` and the usual coreutils (`mktemp`,
# `cp`, `mkdir`, `cat`, `rm`, `dirname`), and the check it calls adds `awk` and `sort` - so the
# pair needs `bash`, `awk`, `sort` and those coreutils. This header is the one place that lists
# the requirement; `scripts/check-all.sh` points here instead of repeating a list that can
# drift. The fixture is removed on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/scripts/check-deny-coverage.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The fixture is a chain, one manifest shape per link: `inherit` -> `ws` -> `ren` -> `tab` ->
# `plain` -> `target` -> `triple` -> `table` -> `builddep` -> `build` -> `spread` ->
# `spreadtail` -> `override` -> `shadowed` -> `tblreal` -> `inlinetail` -> `tailws` ->
# `quotedws` -> `singlews`. A link the parser loses breaks the chain (the members after it stop
# being reachable), so the covered case and that link's own case fail. The first link is a
# rename the root applies in `[workspace.dependencies]`, which the member's own manifest cannot
# show: `inherit` writes `inherited.workspace = true` and the edge goes to `ws`. The chain says
# that a shape broke, not which one, and only a `deny` case reaches the `denies` branch: the
# covered case runs the chain's default lists, which never pair a reachable member with a denied
# one, so a lost edge there fails as `has no entry` and never proves that a read edge is compared.
# Each link therefore carries its own case below.
fixture() {
  local dir="$1"
  mkdir -p "$dir"/{inherit,ws,ren,tab,plain,target,triple,table,builddep,build,spread,spreadtail}
  mkdir -p "$dir"/{override,shadowed,tblreal,inlinetail,tailws,quotedws,singlews}
  # The shapes are the point, not these tables: the members inherit `version` and their shared
  # dependencies, so the way those tables are written is one Cargo accepts - including the
  # spanned shapes below, where an inline table stays on one line but an array value inside it
  # continues on the following lines (the shape the root `Cargo.toml`'s `sqlx` uses). The fixture
  # as a whole is not a workspace Cargo loads - the members have no targets (no `src/lib.rs`, no
  # `[lib]`), so a `cargo metadata` based reader would have to add them first. That is a property
  # of this fixture; the reader notes in `scripts/check-deny-coverage.sh` give it as the second of
  # the two reasons the gate keeps its own reader (the first being that the gate has no jq/python),
  # and the same notes say what adding a shape here costs (a chain link *and* a `deny` case).
  cat >"$dir/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"

members = [
    "inherit",
    "ws",
    "ren",
    "tab",
    "plain",
    "target",
    "triple",
    "table",
    "builddep",
    "build",
    "spread",
    "spreadtail",
    "override",
    "shadowed",
    "tblreal",
    "inlinetail",
    "tailws",
    "quotedws",
    "singlews",
]

[workspace.package]
version = "0.0.0"

[workspace.dependencies]
ws = { path = "ws" }
inherit = { path = "inherit" }
inherited = { package = "ws", path = "ws" }
ren = { path = "ren" }
tab = { path = "tab" }
plain = { path = "plain" }
target = { path = "target" }
triple = { path = "triple" }
table = { path = "table" }
builddep = { path = "builddep" }
build = { path = "build" }
# A rename the root applies whose `features` array spans lines inside the inline table (the
# inline table itself is on one line, only the array value continues): `spread` names the alias
# `rootmulti`, the edge goes to `spreadtail`.
rootmulti = { package = "spreadtail", path = "spreadtail", features = [
    "x",
] }
# A rename under a name a member also declares itself: `override` writes `shadowed` with its own
# `path`, so its edge goes to the member `shadowed` and this `package = "outsider"` is not it -
# `outsider` is not a member, so applying this rename to that line would drop the edge.
shadowed = { package = "outsider", path = "outsider" }
# A rename reached through a table-form dependency: `shadowed` writes `[dependencies.tbl_alias]`
# with `workspace = true`, so the edge goes to `tblreal`.
tbl_alias = { package = "tblreal", path = "tblreal" }
# The same inheritance written inside an inline table: `tblreal` writes
# `inline_alias = { workspace = true }`, the edge goes to `inlinetail`.
inline_alias = { package = "inlinetail", path = "inlinetail" }
# A rename inherited through a `workspace = true` pair that is written on the last line of a
# spanned `features` array: `inlinetail` writes `tail_alias = { features = [ ... ], workspace =
# true }`, so the edge goes to `tailws`.
tail_alias = { package = "tailws", path = "tailws" }
# A rename under a name a member also declares itself, next to a `features` array whose element is
# the string "workspace = true": `tailws` writes `quotedws` with its own `path`, so the edge goes
# to the member `quotedws` and this `package = "outsider"` is not it - reading that quoted element
# as an inheritance marker would apply the rename and drop the edge.
quotedws = { package = "outsider", path = "outsider" }
# The same rename, reached from an inline table that stays on one line: `quotedws` also writes
# `singlews = { path = ..., features = [ " workspace = true" ] }`, and only the quotes - not the
# whitespace inside them - may hide that element from the inheritance scan. The leading space in
# the element is what a scan that reads the raw line mistakes for the pair's key position.
singlews = { package = "stranger", path = "stranger" }
EOF
  # A rename the root applies: the member's manifest only names the alias it inherits.
  cat >"$dir/inherit/Cargo.toml" <<'EOF'
[package]
name = "inherit"
version.workspace = true

[dependencies]
inherited.workspace = true
EOF
  # Spaces inside the table header and a quoted dependency key.
  cat >"$dir/ws/Cargo.toml" <<'EOF'
[package]
name = "ws"
version.workspace = true

[ dependencies ]
"ren" = { path = "../ren" }
EOF
  # A `package = ...` rename on the dependency's own line.
  cat >"$dir/ren/Cargo.toml" <<'EOF'
[package]
name = "ren"
version.workspace = true

[dependencies]
alias = { package = "tab", path = "../tab" }
EOF
  # The same rename as a table, with spaces inside the dotted header.
  cat >"$dir/tab/Cargo.toml" <<'EOF'
[package]
name = "tab"
version.workspace = true

[ dev-dependencies.tab_alias ]
package = "plain"
path = "../plain"
EOF
  # A plain `name.workspace = true` line.
  cat >"$dir/plain/Cargo.toml" <<'EOF'
[package]
name = "plain"
version.workspace = true

[dependencies]
target.workspace = true
EOF
  # A target-specific dependency table, with the target scope as a quoted key.
  cat >"$dir/target/Cargo.toml" <<'EOF'
[package]
name = "target"
version.workspace = true

[target.'cfg(unix)'.dependencies]
triple.workspace = true
EOF
  # The same table with a bare target triple, which is a different input: no quotes to strip.
  cat >"$dir/triple/Cargo.toml" <<'EOF'
[package]
name = "triple"
version.workspace = true

[target.x86_64-unknown-linux-gnu.dependencies]
table.workspace = true
EOF
  # The dependency as a table of its own.
  cat >"$dir/table/Cargo.toml" <<'EOF'
[package]
name = "table"
version.workspace = true

[dependencies.builddep]
path = "../builddep"
EOF
  # The same, as a build dependency.
  cat >"$dir/builddep/Cargo.toml" <<'EOF'
[package]
name = "builddep"
version.workspace = true

[build-dependencies.build]
path = "../build"
EOF
  # A rename whose `features` array spans lines inside the inline table: the row runs until the
  # closing line, and the continuation lines belong to the dependency - they are not dependency
  # names (`package`, `path`) of their own.
  cat >"$dir/build/Cargo.toml" <<'EOF'
[package]
name = "build"
version.workspace = true

[dependencies]
spread_alias = { package = "spread", path = "../spread", features = [
    "x",
] }
EOF
  # A rename inherited from the root, whose inline table carries a spanned `features` array.
  cat >"$dir/spread/Cargo.toml" <<'EOF'
[package]
name = "spread"
version.workspace = true

[dependencies]
rootmulti.workspace = true
EOF
  cat >"$dir/spreadtail/Cargo.toml" <<'EOF'
[package]
name = "spreadtail"
version.workspace = true

[dependencies]
override = { path = "../override" }
EOF
  # The dependency as a table, under a key the root also uses for a rename, but with the member's
  # own `path`: the edge goes to `shadowed`, and the root's `package = "outsider"` for that key
  # does not apply (the member did not inherit it).
  cat >"$dir/override/Cargo.toml" <<'EOF'
[package]
name = "override"
version.workspace = true

[dependencies.shadowed]
path = "../shadowed"
EOF
  # A rename inherited through a table-form dependency rather than a `name.workspace = true` line.
  cat >"$dir/shadowed/Cargo.toml" <<'EOF'
[package]
name = "shadowed"
version.workspace = true

[dependencies.tbl_alias]
workspace = true
EOF
  cat >"$dir/tblreal/Cargo.toml" <<'EOF'
[package]
name = "tblreal"
version.workspace = true

# The inheritance written inside an inline table rather than as `name.workspace = true`.
[dependencies]
inline_alias = { workspace = true }
EOF
  # The inheritance written after a spanned `features` array: the inline table stays on one line,
  # only the array value does, and `workspace = true` closes both on the last line.
  cat >"$dir/inlinetail/Cargo.toml" <<'EOF'
[package]
name = "inlinetail"
version.workspace = true

[dependencies]
tail_alias = { features = [
    "x",
], workspace = true }
EOF
  # The dependency declared with its own `path`, next to a `features` array that contains the
  # string "workspace = true": that element must not be read as an inheritance marker (the root
  # renames this very key to the non-member `outsider`), so the edge goes to `quotedws`.
  cat >"$dir/tailws/Cargo.toml" <<'EOF'
[package]
name = "tailws"
version.workspace = true

[dependencies]
quotedws = { path = "../quotedws", features = [
    "workspace = true",
] }
EOF
  # The same shape as `tailws`, but with the whole inline table on one line: a `features` array of
  # one string element that only reads like an inheritance marker. The quotations are what hide it,
  # so a scan that stops at whitespace instead of at the quote drops the edge to `singlews`.
  cat >"$dir/quotedws/Cargo.toml" <<'EOF'
[package]
name = "quotedws"
version.workspace = true

[dependencies]
singlews = { path = "../singlews", features = [ " workspace = true" ] }
EOF
  cat >"$dir/singlews/Cargo.toml" <<'EOF'
[package]
name = "singlews"
version.workspace = true
EOF
}

# `deny_of` holds one layer per member. The chain means a member reaches the links after it and
# nothing before it, so each layer denies exactly the members earlier in the chain; the check
# has to reproduce that closure from the manifests. Each value is a space-separated list of
# member names (trailing space included), which is why it is left unquoted where it is written.
order=(inherit ws ren tab plain target triple table builddep build spread spreadtail
       override shadowed tblreal inlinetail tailws quotedws singlews)
declare -A deny_of=()
reset_deny() {
  local i j
  deny_of=()
  for ((i = 0; i < ${#order[@]}; i++)); do
    deny_of[${order[i]}]=""
    for ((j = 0; j < i; j++)); do
      deny_of[${order[i]}]+="${order[j]} "
    done
  done
}

write_deny_toml() {
  local file="$1" layer entry
  {
    echo "# Fixture for scripts/check-deny-coverage-selftest.sh: one layer per member, so a"
    echo "# missing or an extra entry is the only way this file can be inconsistent."
    echo "crates = ["
    for layer in "${order[@]}"; do
      echo "  { name = \"$layer\", deny = ["
      # Unquoted on purpose (see `deny_of`): the value is a space-separated list of names.
      for entry in ${deny_of[$layer]}; do
        echo "      { name = \"$entry\" },"
      done
      echo "  ] },"
    done
    echo "]"
  } >"$file"
}

# One run's verdict: the expected exit code, and `want_text` as a substring of the output when
# it is not empty.
expect() {
  local label="$1" out="$2" rc="$3" want_rc="$4" want_text="$5"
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

# One case: a fresh copy of the fixture with the chain's default deny lists, then one run of the
# check expected to exit `want_rc` and to print `want_text` when it is not empty. `mode` says how
# `layer`'s list is changed first: `deny` adds `entry` to it (the edge must then be reported as
# `layer ... denies ...`), `omit` drops `entry` from it (the member must then be reported as
# `layer ... has no entry for workspace member ...`). An empty `layer` leaves the lists untouched.
run_case() {
  local mode="$1" label="$2" layer="$3" entry="$4" want_rc="$5" want_text="$6"
  local dir out rc=0 e kept=""
  dir="$tmp/$label"
  cp -R "$tmp/base" "$dir"
  reset_deny
  if [[ -n "$layer" ]]; then
    case "$mode" in
      deny) deny_of["$layer"]+="$entry " ;;
      omit)
        # Unquoted on purpose (see `deny_of`): the value is a space-separated list of names.
        for e in ${deny_of[$layer]}; do
          [[ "$e" == "$entry" ]] && continue
          kept+="$e "
        done
        deny_of["$layer"]="$kept"
        ;;
      *)
        echo "FAIL: $label: unknown mode: $mode" >&2
        return 1
        ;;
    esac
  fi
  write_deny_toml "$dir/deny.toml"
  out="$("$CHECK" "$dir" 2>&1)" || rc=$?
  expect "$label" "$out" "$rc" "$want_rc" "$want_text"
}

# One case with the workspace given as a relative path: the check `cd`s into it and then still
# reads the root `Cargo.toml` for the renames it applies, so a relative path has to be made
# absolute once instead of being resolved a second time against itself. The cases above pass an
# absolute path and pin the reader; this one pins the entry point that takes the directory.
run_case_relative() {
  local label="$1" want_rc="$2" want_text="$3"
  local dir out rc=0
  dir="$tmp/$label"
  cp -R "$tmp/base" "$dir"
  reset_deny
  write_deny_toml "$dir/deny.toml"
  out="$(cd "$tmp" && "$CHECK" "$label" 2>&1)" || rc=$?
  expect "$label" "$out" "$rc" "$want_rc" "$want_text"
}

# A directory that is not a workspace: the check reads both files from the directory it is given,
# so a missing one has to be reported as `error: ...` with exit 1 - the same code as a missing
# directory - and not as awk's own 2, which is what the contract reserves for a wrong command
# line. Each case removes one of the two files from an otherwise complete fixture.
run_case_missing_file() {
  local label="$1" file="$2" want_text="$3"
  local dir out rc=0
  dir="$tmp/$label"
  cp -R "$tmp/base" "$dir"
  reset_deny
  write_deny_toml "$dir/deny.toml"
  rm "$dir/$file"
  out="$("$CHECK" "$dir" 2>&1)" || rc=$?
  expect "$label" "$out" "$rc" 1 "$want_text"
}

# `-h` is the one success path whose text *is* the output (a green run only prints its summary
# line), so it has to reach stdout and stderr has to stay empty; a caller piping the help gets
# nothing when it is written to stderr.
run_case_help() {
  local out err rc=0
  out="$("$CHECK" --help 2>"$tmp/help.stderr")" || rc=$?
  err="$(cat "$tmp/help.stderr")"
  if [[ -n "$err" ]]; then
    echo "FAIL: help: --help wrote to stderr: $err" >&2
    return 1
  fi
  expect help "$out" "$rc" 0 "usage: check-deny-coverage.sh"
}

# The other half of the exit-code contract: help is the one argument that is not a command line,
# and 2 is what a command line that is wrong gets - more than one directory, or an option that is
# not `-h`/`--help`. Both print the same text as an error, on stderr.
run_case_usage() {
  local label="$1" want_text="$2"
  shift 2
  local out rc=0
  out="$("$CHECK" "$@" 2>&1)" || rc=$?
  expect "$label" "$out" "$rc" 2 "$want_text"
}

fixture "$tmp/base"
status=0

run_case deny covered "" "" 0 \
  "every layer names every workspace member it cannot see" || status=1
run_case_relative covered-relative 0 \
  "every layer names every workspace member it cannot see" || status=1
# The entry point, not the reader: these pin what a caller sees when the directory is not a
# workspace, and that help is output rather than an error.
run_case_missing_file no-cargo-toml Cargo.toml "has no Cargo.toml" || status=1
run_case_missing_file no-deny-toml deny.toml "has no deny.toml" || status=1
run_case_help || status=1
run_case_usage two-directories "usage: check-deny-coverage.sh" one two || status=1
run_case_usage unknown-option "usage: check-deny-coverage.sh" --nope || status=1
run_case deny inherit-denies-ws inherit ws 1 \
  "layer inherit denies ws, which it depends on" || status=1
run_case deny ws-denies-ren ws ren 1 \
  "layer ws denies ren, which it depends on" || status=1
run_case deny ren-denies-tab ren tab 1 \
  "layer ren denies tab, which it depends on" || status=1
run_case deny tab-denies-plain tab plain 1 \
  "layer tab denies plain, which it depends on" || status=1
run_case deny plain-denies-target plain target 1 \
  "layer plain denies target, which it depends on" || status=1
run_case deny target-denies-triple target triple 1 \
  "layer target denies triple, which it depends on" || status=1
run_case deny triple-denies-table triple table 1 \
  "layer triple denies table, which it depends on" || status=1
run_case deny table-denies-builddep table builddep 1 \
  "layer table denies builddep, which it depends on" || status=1
run_case deny builddep-denies-build builddep build 1 \
  "layer builddep denies build, which it depends on" || status=1
run_case deny build-denies-spread build spread 1 \
  "layer build denies spread, which it depends on" || status=1
run_case deny spread-denies-spreadtail spread spreadtail 1 \
  "layer spread denies spreadtail, which it depends on" || status=1
run_case deny spreadtail-denies-override spreadtail override 1 \
  "layer spreadtail denies override, which it depends on" || status=1
run_case deny override-denies-shadowed override shadowed 1 \
  "layer override denies shadowed, which it depends on" || status=1
run_case deny shadowed-denies-tblreal shadowed tblreal 1 \
  "layer shadowed denies tblreal, which it depends on" || status=1
run_case deny tblreal-denies-inlinetail tblreal inlinetail 1 \
  "layer tblreal denies inlinetail, which it depends on" || status=1
run_case deny inlinetail-denies-tailws inlinetail tailws 1 \
  "layer inlinetail denies tailws, which it depends on" || status=1
run_case deny tailws-denies-quotedws tailws quotedws 1 \
  "layer tailws denies quotedws, which it depends on" || status=1
run_case deny quotedws-denies-singlews quotedws singlews 1 \
  "layer quotedws denies singlews, which it depends on" || status=1
run_case omit build-omits-ws build ws 1 \
  "layer build has no entry for workspace member ws" || status=1

if (( status != 0 )); then
  echo "error: scripts/check-deny-coverage.sh no longer behaves as the fixture expects (see the FAIL case above)" >&2
  exit 1
fi

echo "scripts/check-deny-coverage.sh: every dependency shape the reader lists is read, and every"
echo "layer list is compared"
