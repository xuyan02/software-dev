#!/usr/bin/env bash
#
# Check that `deny.toml` still mentions every workspace member.
#
# `deny.toml` is the only place the dependency direction of each layer is checked, and
# `cargo deny check` can only report an edge whose package it is told about: a member that
# appears nowhere in the layer lists is a hole in the rule while the check stays green.
# (Which layer may see which package cannot be recovered from the file - each layer lists
# what it may *not* see - so the invariant checked here is "every member is named, every
# name is a member", and `scripts/new-project.sh` writes each new package name into every
# layer's list so that a generated project is denied where the others are.)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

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

names=()
for member in $members; do
  manifest="$member/Cargo.toml"
  if [[ ! -f "$manifest" ]]; then
    echo "error: member $member has no Cargo.toml" >&2
    exit 1
  fi
  name="$(awk -F'"' '/^name *=/{print $2; exit}' "$manifest")"
  if [[ -z "$name" ]]; then
    echo "error: cannot read the package name of $member" >&2
    exit 1
  fi
  names+=("$name")
done

mentioned="$(
  awk '
    /^crates = \[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside {
      rest = $0
      while (match(rest, /name = "[^"]*"/)) {
        print substr(rest, RSTART + 8, RLENGTH - 9)
        rest = substr(rest, RSTART + RLENGTH)
      }
    }
  ' deny.toml | sort -u
)"

if [[ -z "$mentioned" ]]; then
  echo "error: cannot read the [bans] crates lists from deny.toml" >&2
  exit 1
fi

status=0
for name in "${names[@]}"; do
  if ! grep -qxF "$name" <<<"$mentioned"; then
    echo "error: workspace member $name is not named in deny.toml; it has no dependency-direction rule" >&2
    status=1
  fi
done
while IFS= read -r name; do
  [[ -n "$name" ]] || continue
  found=0
  for member in "${names[@]}"; do
    if [[ "$member" == "$name" ]]; then
      found=1
      break
    fi
  done
  if (( found == 0 )); then
    echo "error: deny.toml names $name, which is not a workspace member" >&2
    status=1
  fi
done <<<"$mentioned"

if (( status != 0 )); then
  exit 1
fi

echo "deny.toml names every workspace member and nothing else"
