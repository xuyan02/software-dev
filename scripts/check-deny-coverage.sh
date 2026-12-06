#!/usr/bin/env bash
#
# Check that `deny-layers.toml` names, in every layer, exactly the workspace members that
# layer may not see.
#
# usage: check-deny-coverage.sh [workspace-dir]
#
# The workspace to check is this repository, or the directory named on the command line; its
# `Cargo.toml` (the members, and the renames the root applies under
# `[workspace.dependencies]`) and its `deny-layers.toml` (the layer lists) are read from there
# and never from the repository this script lives in. Only
# `scripts/check-deny-coverage-selftest.sh` passes a directory - a fixture workspace.
#
# `deny-layers.toml` is the only place the dependency direction of each layer is checked, and
# it cannot be `deny.toml`: a `[bans] deny` entry is workspace-wide (a crate is banned,
# optionally unless a wrapper is a direct dependent), not "this package may not see that
# one", and cargo-deny 0.22 treats the `[bans] version` / `[bans] crates` keys the rule used
# to be written with as unknown keys - a hard error that fails the whole configuration. So the
# rule lives in its own file, and an edge a layer's list never mentions is a hole in the rule
# while the check stays green.
#
# Two shapes of that hole are checked here, and both come from the same fact - the rule is
# "this layer may not see that package", so the list is only a decision if it covers what
# the layer cannot see:
#
#   1. every name in a list is a member, and no layer names itself (a list holds the members
#      the layer may not see, so its own name is not a decision it can make);
#   2. every layer names every member it cannot reach. A layer that lists three packages out
#      of twenty-six has no decision about the other twenty-three, and a reversed edge into
#      one of those goes unreported. A layer must also *not* name a member it can reach: that
#      direction is legal, so listing it denies an edge cargo resolves.
#
# A member that every declared layer can reach is named by none of them, and that is in step:
# no layer has a decision to make about a member it may see. So "named by some layer" is not a
# condition of its own, and the set of layers is itself a declaration this script does not
# make - deleting a layer block shows up as a diff, not as an error here.
#
# "Can reach" is the transitive closure of the workspace-internal `dependencies`,
# `dev-dependencies` and `build-dependencies` of each member, read from the manifests - the
# edges the direction rule is about, and why a direct dependency alone is not enough.
# Cargo accepts several shapes for those edges (a `[target.'cfg(unix)'.dependencies]` table, a
# `[dependencies.<name>]` table, quoted keys, spaces inside the header, a `package = "..."`
# rename, ...). Which of those shapes the reader below reads, and what a shape outside that list
# costs, is stated once in the reader's own note; `scripts/check-deny-coverage-selftest.sh` (run
# by `scripts/check-all.sh`) pins a case per shape it covers.
#
# The shape of `deny-layers.toml` is part of that contract, because the layer lists are read
# line by line: one layer per line as `{ name = "<member>", deny = [`, then one
# `{ name = "<member>" }` per entry. A list opened on a line without a layer name is reported
# as an error instead of being skipped - a layer this reader cannot see would drop its whole
# list, and every check below would then pass over the layers that are left.
#
# `scripts/new-project.sh` writes each new package name into every layer's list, so a
# generated project starts out denied where the others are.
set -euo pipefail

# The one argument, or this repository. Made absolute before the `cd`: the root `Cargo.toml` is
# read again below (for the renames the root applies), and `$WORKSPACE/Cargo.toml` after the `cd`
# would resolve a relative `$WORKSPACE` against itself - `check-deny-coverage.sh app` would read
# `app/app/Cargo.toml`, and the renames would be empty, so every edge written as an inherited
# alias would be dropped without a word.
WORKSPACE="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
WORKSPACE="$(cd "$WORKSPACE" && pwd)"
cd "$WORKSPACE"

members="$(
  awk '
    /^members *= *\[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside && /"/ { gsub(/[",]/, ""); gsub(/^[[:space:]]+|[[:space:]]+$/, ""); if ($0 != "") print }
  ' Cargo.toml
)"

if [[ -z "$members" ]]; then
  echo "error: cannot read the workspace members from Cargo.toml" >&2
  exit 1
fi

# Package name -> manifest, so the dependency graph and the deny lists can be joined by the
# name the layers use.
declare -A manifest_of=()
names=()
for member in $members; do
  manifest="$member/Cargo.toml"
  if [[ ! -f "$manifest" ]]; then
    echo "error: member $member has no Cargo.toml" >&2
    exit 1
  fi
  name="$(awk -F'"' '/^name *=/{print $2; exit}' "$manifest")"
  if [[ -z "$name" ]]; then
    echo "error: cannot read the package name of $manifest" >&2
    exit 1
  fi
  if [[ -n "${manifest_of["$name"]:-}" ]]; then
    echo "error: two members are named $name ($member and ${manifest_of["$name"]})" >&2
    exit 1
  fi
  manifest_of["$name"]="${manifest#"Cargo.toml"}"
  names+=("$name")
done

is_member() {
  local candidate="${1:-}"
  [[ -n "${manifest_of["$candidate"]:-}" ]]
}

# The awk program below reads the dependency tables of one manifest: `dependency_targets` runs it
# for a member's declarations, `workspace_renames` for the root's renames. It prints the names as
# written - the root's renames are applied by `dependency_targets`, not here. Cargo writes the same
# workspace-internal edge in more than one shape, and an edge this reader cannot read is an edge
# the closure below silently loses - the layer lists then stay green while a reversed edge passes
# unreported:
#
# Why a reader at all, rather than `cargo metadata --format-version 1` and its
# `packages[].dependencies[]`? That is the shorter route, and the one a metadata reader would
# take, but the gate guarantees `cargo` and a shell, not `jq` or `python` to read that JSON. The
# metadata route would replace this TOML reader with a JSON one - the same kind of hand-written
# parser, over a format whose escaping rules are harder. If `jq` ever becomes a gate dependency,
# the trade can be revisited.
#
# The shapes it reads are the list below. Two mechanisms carry most of them: a header whose scope
# is a quoted key (the `target.*` tables) and a dependency written as a table of its own. The rest
# is what a manifest in this repository writes today: the root's
# `image_lib = { package = "image", ... }` is a rename that
# `projects/foundry/crates/agent-runtime` inherits with `image_lib.workspace = true`, so the
# root's renames are read and applied to inherited names - the alias is not the package Cargo
# resolves; and the root's `sqlx` is an inline table whose `features` array spans lines, the one
# shape in this repository where a dependency's value spans lines, so a reader that does not
# carry the row to its closing line loses a pair written there.
# Spaces inside a header and `package = ...` inside a table body are those same two header and
# rename mechanisms, read explicitly.
#
#   [dependencies]                     name.workspace = true / name = { path = ... }
#   [dev-dependencies] / [build-dependencies]   the same, other kinds
#   [target.'cfg(unix)'.dependencies]  the same table, scoped to a target
#   [target.x86_64-unknown-linux-gnu.dependencies]
#   [dependencies.<name>]              the dependency as a table of its own
#   [dev-dependencies.<name>] / [build-dependencies.<name>]   the same, other kinds
#   [ dependencies ]                   spaces around the keys are ignored, as TOML allows
#   "name" = ... / 'name' = ...        a quoted key names the same dependency
#   alias = { package = "name", ... }  the edge goes to `name`, not to the local alias
#   alias = { ..., features = [        an inline table stays on one line, but an array value
#       "x",                           inside it may span lines (the root's `sqlx` is written
#   ], workspace = true }              that way): the continuation lines belong to `alias`
#                                      and are not dependency names of their own, and a
#                                      `workspace = true` pair on one of them (after the array
#                                      closes) still marks `alias` as inherited - a quoted
#                                      "workspace = true" element of the array does not
#   [dependencies.alias] + package = "name"     the same rename, written as a table
#   alias = { ..., features = [        the same rename with the row spanning lines: the row
#       "x",                           stays open to its closing `}`, so a `package = "name"`
#   ], package = "name" }              pair after the array still renames it (Cargo accepts
#                                      newlines inside the array, not between two pairs of the
#                                      inline table - see the boundary note below)
#   alias.package = "name"             the same rename written as dotted keys. Cargo reads
#   alias.path = "../name"             `alias.<field>` lines as one dependency named `alias`:
#                                      the edge goes to the package named by `package`, and a
#                                      dependency whose fields are written this way without a
#                                      `package` line keeps the alias as its name
#   alias.workspace = true             the dotted spelling of an inherited dependency: the
#                                      alias is resolved through the root's rename like the
#                                      `name.workspace = true` line
#
# A `name.workspace = true` line inherits the root's `[workspace.dependencies]` entry, and a
# rename written there is invisible in the member's own manifest: the member names the alias,
# the edge goes to the package. So the root's renames are read once (`workspace_renames`) and
# applied to the names a member inherits (`dependency_targets`). A dependency the member writes
# itself (`path = ...`, a version, `package = ...`) names its own target: the root's alias of the
# same spelling is a different dependency, and Cargo resolves the member's own line.
#
# Every shape Cargo accepts for a dependency entry is on this list: a header, a quoted key, a
# table of its own, an inline table (on one line, or spanning lines when an array value inside it
# does), dotted keys, a `[workspace.dependencies]` rename and the `workspace = true` inheritance
# that reads it. A newline between two pairs of an inline table is not one of its shapes: Cargo
# rejects it (`newlines are unsupported in inline tables`), so a manifest written that way fails
# to load before any gate reads it - the row-continuation reading above exists for the array
# shape, which Cargo does accept. The list is also the boundary: a shape Cargo accepts that is
# not on it is still lost silently, so
# `scripts/check-all.sh`'s "a hole in a shape it reads fails here instead of leaving the lists
# green" holds for the enumerated shapes only. `scripts/check-deny-coverage-selftest.sh` pins one
# fixture per shape it covers - plain, target-scoped, table-form, a rename written in the member's
# own manifest, and a rename inherited from `[workspace.dependencies]` - and, on every one of
# them, that a layer omitting a member it cannot reach fails. A shape on this list without a
# fixture is unpinned, so changing the reader for it needs a fixture and its deny cases in that
# self-test (and, when the shape renames a package, a `[workspace.dependencies]` entry in the
# fixture's root manifest for the inherited form). The three rename spellings - an inline table
# on one line, an inline table spanning lines, and dotted keys - are held to the same answer as
# `cargo metadata` reports for the same manifests; a reader that loses one prints the alias and
# the closure drops the edge, which the self-test's `reachable` case then catches.
#
# So the header is split on `.` outside quotes (the target scopes are quoted keys that may
# themselves contain dots), each segment is stripped of spaces and quotes, and a segment named
# `dependencies` / `dev-dependencies` / `build-dependencies` starts a dependency table. If it is
# the last segment, the table holds the `key = ...` lines; otherwise the next segment names the
# dependency. `package = "..."` names the real package behind a local alias.
#
# The awk variable `mode` selects what it prints: unset prints the dependency names a manifest
# declares, with a `<TAB>1` after each name the member inherits from the root, and
# `dependency_targets` then resolves those inherited names through the root's renames, so what
# it returns are packages rather than the names as written; `mode=renames` prints the
# `alias<TAB>package` pairs of the root's `[workspace.dependencies]` (`workspace_renames`). Both
# outputs are read from the table shapes above through the same code.
dep_reader_awk="$(cat <<'AWK'
    function trim(s) {
      gsub(/^[[:space:]]+/, "", s)
      gsub(/[[:space:]]+$/, "", s)
      return s
    }
    # A key may be written bare, double-quoted or literal ('...'); all three name it.
    function unquote(s,   first, last) {
      s = trim(s)
      first = substr(s, 1, 1)
      last = substr(s, length(s), 1)
      if (length(s) >= 2 && ((first == "\"" && last == "\"") || (first == sq && last == sq)))
        s = substr(s, 2, length(s) - 2)
      return s
    }
    # A trailing # starts a comment on any line this reader sees - a table header or a
    # dependency line, including its continuation lines - unless it is inside quotes (the target
    # scope of a header, a quoted path, a quoted features element), so the quotes are tracked.
    function uncomment(line,   i, c, quote, out) {
      out = ""
      quote = ""
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (quote != "") {
          if (c == quote) quote = ""
          out = out c
          continue
        }
        if (c == "\"" || c == sq) {
          quote = c
          out = out c
          continue
        }
        if (c == "#") break
        out = out c
      }
      return out
    }
    # Split a table header into key segments on `.` outside quotes, so a quoted target scope
    # keeps its dots. The segments land in seg; the count is returned.
    function keypath(header,   i, c, quote, cur, n) {
      n = 1
      cur = ""
      quote = ""
      for (i = 1; i <= length(header); i++) {
        c = substr(header, i, 1)
        if (quote != "") {
          if (c == quote) quote = ""
          cur = cur c
          continue
        }
        if (c == "\"" || c == sq) {
          quote = c
          cur = cur c
          continue
        }
        if (c == ".") {
          seg[n++] = unquote(cur)
          cur = ""
          continue
        }
        cur = cur c
      }
      seg[n] = unquote(cur)
      return n
    }
    # A table-form dependency name is held in `pending` - and the `pending_inherit` flag with
    # it - instead of printed as soon as the header is read: the header comes before the lines
    # of the table itself, so a `package = "..."` or a `workspace = true` line inside that
    # table would arrive after the name was printed. Deferring the print to the end of the
    # table (the next header, or END) is what lets such a line say where the edge goes; see
    # the `pending != ""` rules below.
    function flush_pending() {
      if (pending == "") return
      if (mode == "renames") {
        # Only a rename is printed in this mode: the alias is the name the member writes, the
        # package is the edge it declares through `workspace = true`.
        if (pending_in_workspace && pending != pending_alias) print pending_alias "\t" pending
      } else {
        print_name(pending, pending_inherit)
      }
      pending = ""
      pending_inherit = 0
    }
    # Prints one dependency read from a `key = ...` line of a dependency table, in the shape the
    # mode asks for: the name as declared, for `dependency_targets` to resolve, or the root's
    # alias/package pair when the line renames one (`workspace_renames`).
    function emit_row(key, name, inherited) {
      if (mode == "renames") {
        if (in_workspace && name != key) print key "\t" name
        return
      }
      print_name(name, inherited)
    }
    # Prints one dependency name, flagged when inherited, for `dependency_targets` to resolve:
    # that caller has to know whether the member inherits the name from the root
    # (`name.workspace = true`), because only an inherited name is the root's to rename, so the
    # flag travels as a second, tab-separated field. A name the member writes itself is printed
    # alone.
    function print_name(name, inherited) {
      if (inherited) print name "\t1"
      else print name
    }
    # The number of `{` / `[` a line opens minus the ones it closes, outside quotes. A value
    # that ends the line still open continues on the following lines.
    function bracket_delta(line,   i, c, quote, open) {
      open = 0
      quote = ""
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (quote != "") {
          if (c == quote) quote = ""
          continue
        }
        if (c == "\"" || c == sq) {
          quote = c
          continue
        }
        if (c == "{" || c == "[") open++
        else if (c == "}" || c == "]") open--
      }
      return open
    }
    # A dependency row whose inline table has not closed yet (`alias = { ..., features = [`, the
    # `] }` on a later line - the table itself is on one line, only an array value in it spans
    # lines) is held in `row_key`/`row_pkg`/`row_inherit` instead of printed at its first line:
    # the continuation lines belong to it, and a `package = "..."` or a `workspace = true` among
    # them still says where the edge goes (`], workspace = true }` is one line Cargo accepts, the
    # `workspace = true` pair simply arrives after the array closes). Read as rows of their own
    # they would be skipped, and a pair written on the closing line would be lost.
    function flush_row() {
      if (row_key != "") emit_row(row_key, (row_pkg != "" ? row_pkg : row_key), row_inherit)
      row_key = ""
      row_pkg = ""
      row_open = 0
      row_inherit = 0
    }
    # Dotted keys (`alias.package = "name"`, `alias.path = ...`, `alias.workspace = true`) are
    # fields of one dependency named `alias`, not dependencies of their own, so the lines of one
    # alias are joined before the edge is printed. Printing each line as a dependency would read
    # `alias.path` as an edge to `alias` and lose the package a later `alias.package` names - the
    # alias is usually not a member, so the edge would disappear without a word. `dot_pkg` is the
    # package the `package` field named, `dot_inherit` the `workspace = true` field.
    function flush_dot() {
      if (dot_key == "") return
      if (mode == "renames") {
        # Only a rename is printed in this mode: the alias is the name the member writes.
        if (in_workspace && dot_pkg != "" && dot_pkg != dot_key) print dot_key "\t" dot_pkg
      } else {
        print_name((dot_pkg != "" ? dot_pkg : dot_key), dot_inherit)
      }
      dot_key = ""
      dot_pkg = ""
      dot_inherit = 0
    }
    # The field a dotted key sets (`core.package = ...` -> `package`), or "" for a plain
    # `key = ...` line. Whitespace around the dot is legal TOML, so it is allowed here too.
    function dotted_subkey(rest,   s) {
      s = rest
      if (s !~ /^[[:space:]]*\./) return ""
      sub(/^[[:space:]]*\.[[:space:]]*/, "", s)
      if (!match(s, /^[A-Za-z0-9_-]+/)) return ""
      return substr(s, 1, RLENGTH)
    }
    # The value of a dotted `alias.package = "..."` field, or "". It starts at the alias' own
    # `.package` key, so a package name elsewhere on the line (a `features` element) is not read
    # as the rename.
    function dotted_package_value(rest,   s, quote, i, c, out) {
      s = rest
      sub(/^[[:space:]]*\.[[:space:]]*package[[:space:]]*=[[:space:]]*/, "", s)
      quote = substr(s, 1, 1)
      if (quote != "\"" && quote != sq) return ""
      out = ""
      for (i = 2; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (c == quote) return out
        out = out c
      }
      return ""
    }
    # The dependency name a `key = ...` / `key.workspace = ...` / `key.<field> = ...` line
    # declares, or "". The text after the key is left in `key_rest` (for `inherits_workspace`
    # and the dotted fields) and the dotted field, if any, in `key_sub`.
    function deps_key(line,   s, c, quote, i, key, closed) {
      key_rest = ""
      key_sub = ""
      s = line
      sub(/^[[:space:]]+/, "", s)
      c = substr(s, 1, 1)
      if (c == "\"" || c == sq) {
        quote = c
        key = ""
        closed = 0
        for (i = 2; i <= length(s); i++) {
          c = substr(s, i, 1)
          if (c == quote) {
            closed = 1
            break
          }
          key = key c
        }
        if (!closed) return ""
        s = substr(s, i + 1)
      } else if (match(s, /^[A-Za-z0-9_-]+/)) {
        key = substr(s, 1, RLENGTH)
        s = substr(s, RLENGTH + 1)
      } else {
        return ""
      }
      if (s !~ /^[[:space:]]*(\.|=)/) return ""
      key_rest = s
      key_sub = dotted_subkey(s)
      return key
    }
    # Whether the declaration leaves the target to the root: `name.workspace = true`, or
    # `name = { workspace = true, ... }`. Any other line - a `path = ...`, a `package = ...`, a
    # version - names the dependency itself, so the root's alias of the same spelling is not it.
    # The inline-table form runs the same scan as a continuation line, for the same two bounds: the
    # pair has to stand at a key position and outside quotes. A regex over the raw line would let
    # an element of a `features` array that reads `workspace = true` count as the pair, and the root
    # rename it then applies turns a dependency the member declares itself into a package that is
    # not a member - the edge is dropped and the layer lists stay green. Whether that happened
    # would depend on the spacing inside the array, which is why both paths share the scan.
    function inherits_workspace(rest) {
      if (rest ~ /^[[:space:]]*\.[[:space:]]*workspace[[:space:]]*=[[:space:]]*true/) return 1
      if (rest ~ /=[[:space:]]*\{/ && inherits_in_value(rest)) return 1
      return 0
    }
    # Whether a line of a dependency's value - the declaration line itself or a continuation line,
    # one of the lines an array value spans - still says the dependency inherits from the root.
    # `], workspace = true }` closes the array and the inline table's remaining pair in one line,
    # so it is a shape Cargo accepts, not a stray line. Two bounds make it a key, not a
    # coincidence:
    #   - the `workspace` stands at a key position, i.e. after the start of the line, a `{` or a
    #     `,`; a `workspace = true` nested anywhere else is not this table's pair;
    #   - it stands outside quotes: a `features` array may hold the string "workspace = true", and
    #     reading that element as inheritance would run the root's rename over a dependency the
    #     member declares itself - the same silent lost edge this reader exists to avoid.
    function inherits_in_value(line,   i, c, quote, prev, rest) {
      quote = ""
      prev = ""
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (quote != "") {
          if (c == quote) quote = ""
          continue
        }
        if (c == "\"" || c == sq) {
          quote = c
          prev = c
          continue
        }
        if (c == " " || c == "\t") continue
        rest = substr(line, i)
        if ((prev == "" || prev == "{" || prev == ",") &&
            rest ~ /^workspace[[:space:]]*=[[:space:]]*true([[:space:],}]|$)/) return 1
        prev = c
      }
      return 0
    }
    # The value of a `package = "..."` rename on the line, or "". Only a `package` that
    # stands as a key renames a dependency: a dependency whose own name ends in `package`
    # (`my-package = "1"`, a version string rather than an internal one) is not a rename,
    # and reading it as one would drop the edge that line declares.
    function package_name(line,   pat, s, rest, quote, i, c, out) {
      # The leading space stands for the start of the line, so every key is then preceded by
      # whitespace, `{` or `,` and a `package` inside a longer name no longer matches.
      s = " " line
      pat = "[{,[:space:]]package[[:space:]]*=[[:space:]]*[\"" sq "]"
      if (!match(s, pat)) return ""
      rest = substr(s, RSTART + RLENGTH - 1)
      quote = substr(rest, 1, 1)
      out = ""
      for (i = 2; i <= length(rest); i++) {
        c = substr(rest, i, 1)
        if (c == quote) return out
        out = out c
      }
      return ""
    }
    /^[[:space:]]*\[/ {
      # Both deferrals are resolved before the table they belong to is left: `flush_row` still
      # needs `in_workspace` of that table, and the `pending` assigned below would overwrite the
      # one the previous header deferred.
      flush_row()
      flush_pending()
      flush_dot()
      in_deps = 0
      in_workspace = 0
      header = uncomment($0)
      sub(/^[[:space:]]*\[+/, "", header)
      sub(/\]+[[:space:]]*$/, "", header)
      count = keypath(header)
      for (i = 1; i <= count; i++) {
        if (seg[i] != "dependencies" && seg[i] != "dev-dependencies" && seg[i] != "build-dependencies") continue
        # The root's own `[workspace.dependencies]` is where a member's `name.workspace =
        # true` line gets its package: that table is read for renames only.
        in_workspace = (i == 2 && seg[1] == "workspace")
        if (i == count) {
          in_deps = 1
        } else {
          # Not printed here: the lines of the table follow, and a `package = ...` or a
          # `workspace = true` in them still says where the edge goes, so the name is only
          # flushed at the end of the table.
          pending = seg[i + 1]
          pending_alias = pending
          pending_in_workspace = in_workspace
          pending_inherit = 0
        }
        break
      }
      next
    }
    in_deps {
      line = uncomment($0)
      # A continuation line of a row whose inline table is still open (an array value spans
      # lines) is not a dependency row: the only thing it can still say about the edge is
      # `package = "..."` or `workspace = true`, and both are read wherever on such a line they
      # stand as a key (see `inherits_in_value` for the quote handling).
      if (row_open > 0) {
        if (row_pkg == "") {
          pkg = package_name(line)
          if (pkg != "") row_pkg = pkg
        }
        if (!row_inherit && inherits_in_value(line)) row_inherit = 1
        row_open += bracket_delta(line)
        if (row_open <= 0) flush_row()
        next
      }
      key = deps_key(line)
      if (key == "") next
      # A dotted key is one field of the dependency named by the first segment, so it is held
      # (and joined with its sibling fields) instead of printed: the edge is the package the
      # `package` field names, the alias otherwise. A dotted `workspace = true` field marks the
      # alias as inherited exactly like the `name.workspace = true` spelling.
      if (key_sub != "") {
        if (dot_key != "" && dot_key != key) flush_dot()
        dot_key = key
        if (key_sub == "package") {
          pkg = dotted_package_value(key_rest)
          if (pkg != "") dot_pkg = pkg
        } else if (key_sub == "workspace" && inherits_workspace(key_rest)) {
          dot_inherit = 1
        }
        next
      }
      flush_dot()
      # A dependency may itself be named `package`; only a `package = ...` key renames one.
      pkg = (key == "package" ? "" : package_name(line))
      row_key = key
      row_pkg = pkg
      row_inherit = inherits_workspace(key_rest)
      row_open = bracket_delta(line)
      if (row_open > 0) next
      emit_row(key, (pkg != "" ? pkg : key), row_inherit)
      row_key = ""
      row_pkg = ""
      row_inherit = 0
      next
    }
    pending != "" && /^[[:space:]]*package[[:space:]]*=/ {
      pkg = package_name(uncomment($0))
      if (pkg != "") pending = pkg
    }
    pending != "" && /^[[:space:]]*workspace[[:space:]]*=[[:space:]]*true/ {
      pending_inherit = 1
    }
    END {
      flush_row()
      flush_pending()
      flush_dot()
    }
AWK
)"

# The packages each dependency line of `manifest` points at - an inherited alias resolved to the
# package the root renames it to - external ones included; `reachable` keeps the ones that are
# members. The root's renames apply only to a name the member inherits with
# `workspace = true` (the reader marks those): a member that writes the dependency itself - its
# own `path = ...`, its own version - names its own target, and running the root's map over it
# would replace a real member with the alias' package. That name is usually not a member, so the
# edge would be dropped in `reachable` without a word.
dependency_targets() {
  local manifest="$1" name inherited
  [[ -n "$manifest" ]] || return 0
  while IFS=$'\t' read -r name inherited; do
    [[ -n "$name" ]] || continue
    if [[ -n "$inherited" ]]; then
      printf '%s\n' "${workspace_rename_of["$name"]:-$name}"
    else
      printf '%s\n' "$name"
    fi
  done < <(awk -v sq="'" "$dep_reader_awk" "$manifest")
}

# Prints the renames the workspace root applies, as `alias<TAB>package` pairs, read from the same
# `Cargo.toml` the members were listed in. The pairs fill `workspace_rename_of`; a member that
# inherits such an alias (`name.workspace = true`) depends on the package, one that declares the
# name itself does not (see `dependency_targets`).
workspace_renames() {
  local manifest="$1"
  [[ -n "$manifest" ]] || return 0
  awk -v sq="'" -v mode=renames "$dep_reader_awk" "$manifest"
}

# The `alias` -> `package` map, filled once from the root `[workspace.dependencies]` by
# `workspace_renames`; an inherited name that is not in the map passes through unchanged.
declare -A workspace_rename_of=()
while IFS=$'\t' read -r alias pkg; do
  [[ -n "$alias" ]] && workspace_rename_of["$alias"]="$pkg"
done < <(workspace_renames "$WORKSPACE/Cargo.toml")

# Transitive closure of workspace-internal dependencies: the members this package can reach,
# sorted one per line.
reachable() {
  local start="$1"
  local -a frontier=("$start")
  local -a next=()
  local -A seen=()
  local name dep
  seen["$start"]=1
  while (( ${#frontier[@]} > 0 )); do
    next=()
    for name in "${frontier[@]}"; do
      while IFS= read -r dep; do
        [[ -n "$dep" ]] || continue
        is_member "$dep" || continue
        [[ -n "${seen["$dep"]:-}" ]] && continue
        seen["$dep"]=1
        next+=("$dep")
      done < <(dependency_targets "${manifest_of["$name"]:-}")
    done
    frontier=("${next[@]}")
  done
  printf '%s\n' "${!seen[@]}" | sort
}

# One `layer<TAB>entry` line per `{ name = "..." }` inside a layer's `deny = [...]`, plus one
# `layer<TAB>@layer` line per layer header. `@layer` is a marker no package name can collide
# with: the loop below uses it to tell "this line opens a layer" from "this line is an entry",
# so an entry that names its own layer is caught instead of being mistaken for the header.
pairs="$(
  awk '
    /^layers = \[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside {
      if (match($0, /deny = \[/)) {
        if (match($0, /name = "[^"]*"/)) {
          layer = substr($0, RSTART + 8, RLENGTH - 9)
          print layer "\t@layer"
          next
        }
        # No name on the line that opens the list: the layer header is split across lines (or
        # written in some other shape this reader does not follow). Skipping the line would
        # leave that layer unregistered, its whole list unread, and the gate green.
        print "error: deny-layers.toml opens a `deny = [` without a layer name; write each layer as one line: { name = \"...\", deny = [" > "/dev/stderr"
        exit 1
      }
      if (layer != "" && match($0, /name = "[^"]*"/)) {
        print layer "\t" substr($0, RSTART + 8, RLENGTH - 9)
      }
    }
  ' deny-layers.toml
)" || exit 1

if [[ -z "$pairs" ]]; then
  echo "error: cannot read the layer lists from deny-layers.toml" >&2
  exit 1
fi

declare -A layers=()
declare -A denied=()
status=0

while IFS=$'\t' read -r layer entry; do
  [[ -n "$layer" ]] || continue
  if [[ "$entry" == "@layer" ]]; then
    layers["$layer"]=1
    continue
  fi
  if ! is_member "$layer"; then
    echo "error: deny-layers.toml has a layer for $layer, which is not a workspace member" >&2
    status=1
    continue
  fi
  if [[ "$entry" == "$layer" ]]; then
    echo "error: layer $layer names itself; a layer's list is the members it may not see" >&2
    status=1
    continue
  fi
  if ! is_member "$entry"; then
    echo "error: layer $layer names $entry, which is not a workspace member" >&2
    status=1
    continue
  fi
  if [[ -n "${denied["$layer|$entry"]:-}" ]]; then
    echo "error: layer $layer names $entry twice" >&2
    status=1
    continue
  fi
  denied["$layer|$entry"]=1
done <<<"$pairs"

if (( ${#layers[@]} == 0 )); then
  echo "error: deny-layers.toml declares no layer (entries with a deny list)" >&2
  exit 1
fi

for layer in "${!layers[@]}"; do
  declare -A reach=()
  while IFS= read -r dep; do
    [[ -n "$dep" ]] && reach["$dep"]=1
  done < <(reachable "$layer")

  for name in "${names[@]}"; do
    [[ "$name" == "$layer" ]] && continue
    if [[ -n "${reach["$name"]:-}" ]]; then
      if [[ -n "${denied["$layer|$name"]:-}" ]]; then
        echo "error: layer $layer denies $name, which it depends on; the edge and the declaration disagree - see the policy in deny-layers.toml" >&2
        status=1
      fi
      continue
    fi
    if [[ -z "${denied["$layer|$name"]:-}" ]]; then
      echo "error: layer $layer has no entry for workspace member $name; the declaration and the graph disagree - see the policy in deny-layers.toml" >&2
      status=1
    fi
  done
  unset reach
done

if (( ${#denied[@]} == 0 )); then
  echo "error: deny-layers.toml has no layer entries" >&2
  exit 1
fi

if (( status != 0 )); then
  exit 1
fi

echo "deny-layers.toml: every layer names every workspace member it cannot see"
