#!/bin/sh
# The two sshd questions `install.sh` and `install-sshd.sh` both have to answer.
#
# Both scripts have to know "which files name the key command" and "which
# AuthorizedKeysCommand sshd actually uses for the service account": install.sh
# reports it, install-sshd.sh refuses to install a second key source because of
# it and verifies afterwards that the drop-in it wrote is the one sshd reads. The
# answers were written out once per script, which meant a change to the command
# name, to the `-C` argument or to how sshd reports "no command" had to be made
# in both and could not be checked from either. They live here instead, so each
# script keeps only its own policy (what to report, what to refuse).
#
# Sourced, not executed: the callers set `set -eu`. `sshd_effective_dump` is the
# only function that forwards a status from `sshd` - its exit code says whether
# sshd answered; the rest are pure filters over stdin or files, so their status
# only describes the filter, never whether sshd answered.

# Name of the key command, and the line that names it. `sshd` reads the first
# AuthorizedKeysCommand it obtains per Match block, so a host with two of these
# files has one key source that is never consulted.
SSHD_KEY_COMMAND=fornax-arche-authorized-keys
SSHD_KEY_COMMAND_PATTERN='^[[:space:]]*AuthorizedKeysCommand[[:space:]]+[^[:space:]]*fornax-arche-authorized-keys'

# Every readable configuration file that names the command, in the order sshd
# reads them: the main file first, then the drop-ins.
#
#   sshd_named_configs <main_config> <drop_in_dir>
sshd_named_configs() {
    for candidate in "$1" "$2"/*.conf; do
        if [ -r "$candidate" ] && grep -Eq "$SSHD_KEY_COMMAND_PATTERN" "$candidate" 2>/dev/null; then
            printf '%s\n' "$candidate"
        fi
    done
}

# The `sshd -T` dump that answers "which AuthorizedKeysCommand would sshd run
# for this account", and the command line read from it.
#
# The dump is returned as this function's output, not kept in a variable here:
# both callers ask the question in a command substitution (`dump=$(...)`), so a
# variable assigned inside it dies with that subshell - and `set -u` in the
# callers turned their read of it into a shell error ("SSHD_EFFECTIVE_DUMP:
# parameter not set") with sshd's own diagnostic already discarded. What crosses
# back is the dump on stdout plus `sshd`'s own exit status; each caller decides
# what to do with it (install-sshd.sh prints it and exits 65, install.sh hides
# it and reports that it could not check).
#
# Returns non-zero when `sshd -T` itself cannot answer - the caller decides
# whether that is "cannot check" or "not installed".
#
#   sshd_effective_dump <user>
sshd_effective_dump() {
    sshd -T -C "user=$1,host=localhost,addr=127.0.0.1"
}

# The AuthorizedKeysCommand in the dump on stdin, or an empty answer when sshd
# has none (`sshd -T` reports the keyword as `none`).
#
#   sshd_effective_dump <user> | sshd_effective_command
sshd_effective_command() {
    effective=$(sed -n 's/^[Aa]uthorizedkeyscommand //p' | head -n 1)
    case "$effective" in
        none) effective= ;;
    esac
    printf '%s\n' "$effective"
}

# The arguments a file passes to the key command: everything after the command
# path on the first line that names it.
#
#   sshd_command_arguments <file>
sshd_command_arguments() {
    grep -E "$SSHD_KEY_COMMAND_PATTERN" "$1" 2>/dev/null | head -n 1 |
        sed -e 's/^[[:space:]]*AuthorizedKeysCommand[[:space:]]*//' -e 's/^[^[:space:]]*[[:space:]]*//'
}

# What a configuration file serves, as one sentence for the operator.
#
# The shape of the arguments decides it, and the key script has three of them:
# `%u %t %k` (the mapping file), `%u %t %k <file>` (a ready-made authorized_keys)
# and the older `%u %k <file>`, which cats that file directly. Reading only for
# `%t` would report the old form as serving the mapping file - the opposite of
# what it does - and a line that is none of the three serves no known source at
# all. This is the report's half of the dispatch `fornax-arche-authorized-keys`
# performs; that script remains the authority on what it reads.
#
#   sshd_serves <file> <arche_config_dir>
sshd_serves() {
    arguments=$(sshd_command_arguments "$1")
    case "$arguments" in
        '%u %t %k')
            echo "%u %t %k - serves $2/keys (the mapping file)" ;;
        '%u %t %k '*)
            echo "%u %t %k <authorized_keys> - serves the ready-made file ${arguments#%u %t %k }; $2/keys is not read" ;;
        '%u %k '*)
            echo "old form %u %k <file> - the key script cats ${arguments#%u %k } directly; $2/keys is not read. Rewrite it as %u %t %k" ;;
        '%u %k')
            echo "old form %u %k with no file - the key script refuses this call (no key blob, no file), so it serves no key at all; rewrite it as %u %t %k" ;;
        *)
            echo "'$arguments' is not an argument list the key script reads - it is not known to serve $2/keys or any file; it should be %u %t %k" ;;
    esac
}
