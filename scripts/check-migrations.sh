#!/usr/bin/env bash
# An applied migration is immutable.
#
# `sqlx::migrate!` embeds every file under `projects/foundry/migrations` and records the
# checksum of each one it applied; a file whose content changes afterwards makes the migrator
# refuse to run with "migration N was previously applied but has been modified". That call is
# `store.migrate()` on the control plane's startup path
# (`projects/foundry/services/control-plane/src/main.rs`), so the failure is not a compile
# error and not a test failure: it is a deployed binary that cannot start against the database
# it has been running on. `cargo test` migrates a fresh database, where every checksum matches,
# so nothing in the gate ever noticed this - 0079 had to be written because five already applied
# files were edited in place.
#
# The rule is enforced as a lock file. `projects/foundry/migrations.checksums.txt` records the
# sha256 of every migration file, and a file whose content no longer matches its entry fails
# this check. Adding a migration is a deliberate step: `--add` appends the entries of files that
# are not recorded yet and never rewrites one that is, so a modified migration cannot be
# laundered by re-running the script - it stays a failure.
#
# There is one exception, and it is a rule enforced in review rather than by this check: an
# existing entry may be re-recorded by hand only when it can be shown that no database holds
# the version that entry names - e.g. the SQL necessarily fails when it creates its object, so
# the recorded version could never have been applied anywhere. The evidence goes next to the
# record in `projects/foundry/migrations.checksums.txt`: why the old content could not apply,
# and the commit that fixed it (0083 is recorded that way). The evidence is a comment block
# directly above the entry it documents - that is the form `--add` re-sorts without separating
# the two.
#
# This script compares hashes and nothing else: it never reads those blocks, and a working tree
# carries no deployment history, so it cannot tell a re-record from a first record. A re-record
# without evidence therefore still passes here; it has to be rejected in review. What the check
# does guarantee is that `--add` never rewrites an entry (an edited migration cannot be
# laundered by re-running it) and that an evidence block stays adjacent to the record it
# documents, so the reviewer can read it. The same review applies when `--add` records a file
# that already existed but was never recorded: that freezes the file's current content as "the
# version this repository applied", so the reviewer needs a reason to believe it was not edited
# in place since it was created (e.g. `git log --follow -- <file>` shows only the commit that
# added it).
#
# `scripts/check-all.sh` runs this with no argument, so it is part of the one gate.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MIGRATIONS="$ROOT/projects/foundry/migrations"
MANIFEST="$ROOT/projects/foundry/migrations.checksums.txt"

usage() {
  echo "usage: $(basename "$0") [--check|--add]" >&2
  echo "  --check  verify every migration still has the content it was recorded with" >&2
  echo "  --add    record the migrations that are not in the manifest yet (never rewrites one)" >&2
}

mode=check
case "${1:-}" in
  "" | --check) mode=check ;;
  --add) mode=add ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    usage
    exit 2
    ;;
esac

# `sha256sum` on Linux, `shasum` where the coreutils spelling is not installed. The recorded
# value is what both of them print, so the manifest is the same on every machine.
hash_file() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

files=()
while IFS= read -r path; do
  files+=("$path")
done < <(find "$MIGRATIONS" -maxdepth 1 -type f -name '*.sql' | sort)

recorded_names=()
recorded_hashes=()
if [ -f "$MANIFEST" ]; then
  while read -r hash name; do
    [ -n "${name:-}" ] || continue
    case "$hash" in \#*) continue ;; esac
    recorded_names+=("$name")
    recorded_hashes+=("$hash")
  done < "$MANIFEST"
fi

# The hash the manifest holds for `$1`, or a failure when it holds none.
recorded_hash() {
  local index
  for index in "${!recorded_names[@]}"; do
    if [ "${recorded_names[$index]}" = "$1" ]; then
      printf '%s' "${recorded_hashes[$index]}"
      return 0
    fi
  done
  return 1
}

status=0
added="$(mktemp)"
# `--add` replaces the manifest, so the file it is built in lives in the manifest's own directory
# and is `mv`-ed over it: a rename within one file system is atomic, so an interrupted run leaves
# either the old manifest or the new one, never a truncated one. `mktemp` in `/tmp` cannot be
# renamed atomically onto a file in the repository.
sorted="$(mktemp "${MANIFEST}.XXXXXX")"
trap 'rm -f "$added" "$sorted"' EXIT

for path in "${files[@]}"; do
  name="$(basename "$path")"
  actual="$(hash_file "$path")"
  if recorded="$(recorded_hash "$name")"; then
    if [ "$recorded" != "$actual" ]; then
      echo "migrations: $name was already applied and its content changed" >&2
      echo "migrations:   fix the data in a new migration instead of editing an applied one" >&2
      echo "migrations:   an entry may be re-recorded by hand only with proof that no" >&2
      echo "migrations:   database holds it; that proof is checked in review, not here" >&2
      echo "migrations:   (see the rule at the top of this script)" >&2
      status=1
    fi
  elif [ "$mode" = add ]; then
    printf '%s  %s\n' "$actual" "$name" >> "$added"
  else
    echo "migrations: $name is not recorded in ${MANIFEST#"$ROOT"/}" >&2
    echo "migrations:   record a new migration with scripts/check-migrations.sh --add" >&2
    status=1
  fi
done

# A recorded migration that is gone is the same failure from the other side: the checksum of an
# applied version can no longer be reproduced, and every database that ran it is now older than
# the code claims.
for name in "${recorded_names[@]}"; do
  if [ ! -f "$MIGRATIONS/$name" ]; then
    echo "migrations: $name is recorded but no longer in ${MIGRATIONS#"$ROOT"/}" >&2
    status=1
  fi
done

if [ "$mode" = add ]; then
  if [ -s "$added" ]; then
    # Sorted by file name, so adding one migration is one line in the diff. A comment block
    # in front of a record is the evidence the rule above asks for, so it is part of that
    # record: the block is sorted together with the record it precedes instead of each
    # comment line being sorted on its own (`sort -k2` takes a line's second field as its
    # key, so each comment line then sorts by its second word, and the lines of one block
    # land between the records, or after all of them, and the block comes apart).
    # The block's newlines become \001 while it is sorted, so the whole block is one sort
    # line with the record it belongs to; they are turned back into newlines afterwards.
    # A block thus belongs to the record that follows it, and the two must be adjacent: blank
    # lines are skipped (they have no file name, so they would sort to the top of the file as
    # an empty-keyed line), and a block with no record after it is an error instead of a
    # record-less line that the sort would silently move to the first line of the manifest.
    # A block at the end of the manifest is exactly that case, and appending the new records
    # first would hide it by pairing the block with the first of them, so the current manifest
    # is passed as a file of its own and any block still open when it ends is reported. The
    # new records follow as a second file; `$MANIFEST` may not exist yet (first recording).
    existing="$MANIFEST"
    [ -f "$existing" ] || existing=/dev/null
    awk -v manifest="${MANIFEST#"$ROOT"/}" '
      FNR == 1 && NR > 1 && block != "" { exit 1 }   # the block ends the manifest; END reports it
      /^[[:space:]]*$/ { next }
      /^#/ { block = block $0 "\001"; next }
      { printf "%s\t%s%s\n", $2, block, $0; block = "" }
      END {
        if (block != "") {
          print "error: a comment block at the end of " manifest " has no record after it" > "/dev/stderr"
          exit 1
        }
      }
    ' "$existing" "$added" | sort -t "$(printf '\t')" -k1,1 | cut -f2- | tr '\001' '\n' > "$sorted"
    chmod 0644 "$sorted"   # `mktemp` creates 0600; the manifest stays an ordinary readable file
    mv "$sorted" "$MANIFEST"
    echo "migrations: recorded $(wc -l < "$added" | tr -d ' ') new migration(s)"
  fi
  exit "$status"
fi

if [ "$status" -ne 0 ]; then
  exit 1
fi
echo "migrations: ${#files[@]} file(s), every one with the content it was recorded with"
