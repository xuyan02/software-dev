#!/bin/sh
# Install Arche SSH service files.
#
# Usage:
#   sudo ./install.sh /path/to/arche [repos-root]
#
# [repos-root] is the directory the repositories live in (default /srv/arche).
# It must be an absolute path, without quotes, backslashes, carriage returns or
# newlines, and the real directory it names is checked the same way after
# `pwd -P`: it is recorded in /etc/arche/repos-root, which
# foundry-arche-authorized-keys reads in another process and another working
# directory to build the forced command, so the root install.sh names is the root
# agent logins get.
#
# The script does not modify sshd_config. Install exactly one of the two
# documented configurations: deploy/sshd_config.example (serves
# /etc/arche/keys) or the drop-in install-sshd.sh writes (serves a
# control-plane authorized_keys handed over as the fourth argument). sshd keeps
# the first AuthorizedKeysCommand it obtains for a Match block, so the second
# one is never used; the message printed below reports which one is installed.

set -eu

arche_bin=${1:-}
repos_root=${2:-/srv/arche}
service_user=foundry-arche
config_dir=/etc/arche

if [ -z "$arche_bin" ] || [ ! -x "$arche_bin" ]; then
    echo "usage: $0 /path/to/arche [repos-root]" >&2
    exit 64
fi
if [ "$(id -u)" -ne 0 ]; then
    echo "install.sh must run as root" >&2
    exit 77
fi

# The root is handed to another process and embedded in the forced command, so
# its spelling has to be settled here: a relative path would be resolved against
# whatever directory that process runs in, a quote, backslash or carriage return
# cannot be carried in the command line sshd gives the account's shell, and a
# newline cannot even be recorded (the reader takes the first line of
# /etc/arche/repos-root). The checks run on the argument first, where the
# operator can still change it, and again on the resolved path below.
newline=$(printf '\nx')
newline=${newline%x}
cr=$(printf '\rx')
cr=${cr%x}
root_problem=
describe_root_problem() {
    case "$1" in
        "") root_problem="is empty" ;;
        *"$newline"*) root_problem="contains a newline, which /etc/arche/repos-root cannot record: its reader takes the first line" ;;
        *\'*|*\"*|*\\*|*"$cr"*) root_problem="cannot be written into an SSH forced command: it contains a quote, backslash or carriage return: $1" ;;
        /*) root_problem= ;;
        *) root_problem="is not an absolute path: $1" ;;
    esac
}

describe_root_problem "$repos_root"
if [ -n "$root_problem" ]; then
    printf 'repos-root %s\n' "$root_problem" >&2
    exit 64
fi

# Keep the operator as owner when the repository root already exists under
# their home; the service account gets access through ACLs below.
install -d -m 2775 "$repos_root"
# Name the directory the servers will open, not the link used to reach it:
# every later reader of this value (the ACLs below, /etc/arche/repos-root, the
# forced command sshd builds from it) runs with its own working directory.
resolved_root=$(cd "$repos_root" && pwd -P)
# The resolved path is the value that crosses into another process, so it is the
# one that must pass the same checks: /srv/arche-link pointing at
# "/srv/bob's-arche" has a clean argument and an unusable root, and the file
# written below would carry the unusable spelling.
describe_root_problem "$resolved_root"
if [ -n "$root_problem" ]; then
    printf 'the directory %s names resolves to a path that %s\n' "$repos_root" "$root_problem" >&2
    printf 'that resolved path is what %s would record and the forced command uses; install.sh stops before recording it\n' "$config_dir/repos-root" >&2
    exit 64
fi
repos_root=$resolved_root

if ! id "$service_user" >/dev/null 2>&1; then
    useradd --system --home-dir "$repos_root" --shell /bin/sh "$service_user"
fi
# sshd runs the per-key forced command through the account's shell.
usermod --shell /bin/sh "$service_user"

install -d -m 0755 /usr/local/bin
install -m 0755 "$(dirname "$0")/foundry-arche-stdio" /usr/local/bin/foundry-arche-stdio
install -m 0755 "$(dirname "$0")/foundry-arche-authorized-keys" /usr/local/bin/foundry-arche-authorized-keys
install -m 0755 "$arche_bin" /usr/local/bin/arche

install -d -m 0755 "$config_dir"
# The mapping file is opened with a redirection by foundry-arche-authorized-keys,
# so it has to be a regular file - and "create it if it is not one" is the wrong
# answer for everything that is not one: `install -m 0644 /dev/null <dir>` takes
# its last argument as the directory to copy into, writes <dir>/null and exits 0,
# so a directory at this path would end with "Installed Arche SSH service." while
# the reader warns "key mapping ... is a directory" and serves no key at all. A
# fifo, device or socket is not a mapping file either. Only a path with nothing
# at it gets the empty mapping file created.
keys_file=$config_dir/keys
if [ -d "$keys_file" ]; then
    echo "$keys_file is a directory, not the key mapping file itself" >&2
    echo "foundry-arche-authorized-keys reads that path as one file ('type blob repository [mode]'" >&2
    echo "lines) and warns that it is a directory instead, so every key there would be ignored at" >&2
    echo "login; put the keys in that single file (or point ARCHE_KEY_MAP elsewhere), remove the" >&2
    echo "directory and re-run this script" >&2
    exit 74
fi
if [ ! -f "$keys_file" ]; then
    if [ -e "$keys_file" ] || [ -L "$keys_file" ]; then
        echo "$keys_file is not a regular file, so no key mapping can be read from it" >&2
        echo "foundry-arche-authorized-keys reads that path with a redirection: a fifo would block it" >&2
        echo "until a writer appears, and a device or socket carries no key list; replace it with a" >&2
        echo "regular file and re-run this script" >&2
        exit 74
    fi
    install -m 0644 /dev/null "$keys_file"
fi

# sshd starts AuthorizedKeysCommand with its own environment, so the root the
# forced command will use cannot be passed per login: record the root created
# here and let foundry-arche-authorized-keys read it back.
record_file=$config_dir/repos-root
# The record is read back here (to report a root that moved) and published by
# rename below, so it has to be a file: a directory at that path - a
# configuration-management template that "ensures" every path the docs mention is
# a directory, or a repository root written into the record's name by mistake -
# would make the `cat` below fail with a shell-level "Is a directory" under
# `set -eu`, stopping the install with no statement of what is wrong, and the
# rename would move the temporary file *into* that directory and leave the record
# unreadable on the login path. It is judged here, before either.
if [ -d "$record_file" ]; then
    echo "$record_file is a directory, not the file that records the repository root" >&2
    echo "foundry-arche-authorized-keys reads that file with a redirection, which fails on a directory," >&2
    echo "so every SSH login would be refused; remove it (check it holds nothing to keep) and re-run" >&2
    echo "this script, or point install.sh at the root you meant" >&2
    exit 74
fi
# A directory has the fix above; every other non-regular file is judged here,
# before the `cat` below touches it: `-r` is true for a fifo and for a device, so
# a fifo at this path would block the install forever (cat opens it for reading
# and no writer ever comes, and `set -eu` cannot interrupt a call that never
# returns), and a link to /dev/zero would read until memory runs out. The reader
# requires a regular file for the same reason (it opens the record with a
# redirection), so this is the same judgement, made where it can still be named.
if [ -e "$record_file" ] || [ -L "$record_file" ]; then
    if [ ! -f "$record_file" ]; then
        echo "$record_file is not a regular file, so it cannot record the repository root" >&2
        echo "that record is read here and by foundry-arche-authorized-keys as one line of a regular" >&2
        echo "file: a fifo blocks until a writer appears, and a device or socket has no line to read;" >&2
        echo "replace it with a regular file and re-run this script" >&2
        exit 74
    fi
fi
if [ -r "$record_file" ]; then
    recorded=$(cat "$record_file")
    # A record saved with CRLF line endings carries a CR that the reader drops;
    # drop it here too so re-running install.sh does not report a move that is
    # not one.
    recorded=${recorded%"$cr"}
    # Compare the directory each path names, not the way it is spelled: an
    # earlier install may have recorded a link or an unnormalised path.
    if [ -n "$recorded" ] && [ -d "$recorded" ]; then
        recorded=$(cd "$recorded" && pwd -P)
    fi
    if [ -z "$recorded" ]; then
        echo "no repository root recorded in $record_file (it is empty); recording $repos_root" >&2
    elif [ "$recorded" != "$repos_root" ]; then
        echo "repository root moves from $recorded to $repos_root" >&2
        echo "(a repository root set through ARCHE_REPOS_ROOT in sshd's environment still wins)" >&2
    fi
fi
# Publish the record with a temporary file + rename, the way the server publishes
# its own files (util::write_atomic): the reader treats an existing but empty
# record as a broken record instead of silently using the built-in /srv/arche, so
# a write that fails halfway (ENOSPC, a signal) must not be able to truncate the
# value the last install recorded.
record_tmp=$config_dir/.repos-root.$$
if ! printf '%s\n' "$repos_root" > "$record_tmp"; then
    rm -f "$record_tmp"
    echo "cannot write $record_file" >&2
    exit 74
fi
chmod 0644 "$record_tmp"
if ! mv -f "$record_tmp" "$record_file"; then
    rm -f "$record_tmp"
    echo "cannot record the repository root in $record_file" >&2
    exit 74
fi

if command -v setfacl >/dev/null 2>&1; then
    # `setfacl` being installed does not mean this filesystem stores an ACL: NFS
    # without the `acl` option, some fuse and container mounts, and read-only mounts
    # answer `Operation not supported`/`Read-only file system`. By the time this runs
    # the binaries, the keys and the repository-root record are installed, so a
    # refusal here must not end the installation - and must not replace the report
    # this script closes with (which key source is in effect, where the root is
    # recorded) with a bare setfacl error. The grants are therefore attempted once,
    # and the rest only if that host can store them; README.md calls this section
    # "where available", and that is what it now means.
    if setfacl -m "u:$service_user:rwx" "$repos_root" 2>/dev/null; then
        # The service account must be able to traverse the parent directories of
        # a repository root that lives under an operator's home directory.
        parent=$(dirname "$repos_root")
        while [ -n "$parent" ] && [ "$parent" != "/" ]; do
            setfacl -m "u:$service_user:--x" "$parent" 2>/dev/null || true
            parent=$(dirname "$parent")
        done
        find "$repos_root" -type d -exec setfacl -m "u:$service_user:rwx" {} +
        find "$repos_root" -type f -exec setfacl -m "u:$service_user:rw" {} +
        # New repositories and object files are written by the control plane, so
        # carry the service account ACL through the directory defaults.
        find "$repos_root" -type d -exec setfacl -d -m "u:$service_user:rwX" {} +
    else
        echo "setfacl is installed but $repos_root does not take an ACL (NFS without the"
        echo "acl option, a read-only or special mount); the service account was not given"
        echo "access through ACLs. Give it traversal and write access another way (group"
        echo "ownership, or a repository root under a directory it already reaches)."
    fi
fi

# Which key source this host has is decided by sshd's configuration, not by this
# script: the fourth-argument form serves a ready-made authorized_keys file and
# never reads $config_dir/keys, the mapping form reads only that file. sshd keeps
# the first AuthorizedKeysCommand it obtains for a Match block, so two drop-ins
# that name the command mean one of the two key sources is dead while looking
# configured - which is why this reports what is installed instead of telling
# every host to use the same one.
named_configs=$(for candidate in /etc/ssh/sshd_config /etc/ssh/sshd_config.d/*.conf; do
    if [ -r "$candidate" ] && grep -Eq '^[[:space:]]*AuthorizedKeysCommand[[:space:]]+[^[:space:]]*foundry-arche-authorized-keys' "$candidate" 2>/dev/null; then
        printf '%s\n' "$candidate"
    fi
done)
named_count=$(printf '%s\n' "$named_configs" | grep -c . || true)

# A file that names the command is not the same thing as a file sshd reads: a
# drop-in is part of the configuration only when /etc/ssh/sshd_config Includes
# that directory. Ask sshd for the command it would actually run for the service
# account, so the report below cannot present a file as live that sshd never
# reads - and cannot stay silent when sshd has no AuthorizedKeysCommand at all.
effective_command=
effective_checked=no
if effective_dump=$(sshd -T -C "user=foundry-arche,host=localhost,addr=127.0.0.1" 2>/dev/null); then
    effective_checked=yes
    effective_command=$(printf '%s\n' "$effective_dump" | sed -n 's/^[Aa]uthorizedkeyscommand //p' | head -n 1)
fi
case "$effective_command" in
    none) effective_command= ;;
esac

cat <<EOF
Installed Arche SSH service.

1. Exactly one sshd configuration decides where keys come from - install one of:
   - Foundry (the control plane writes the keys):
       sudo ./install-sshd.sh /home/<operator>/.foundry/arche-sshd/authorized_keys "\$USER"
     That drop-in hands sshd that file as the fourth argument; $config_dir/keys
     is NOT read on such a host.
   - standalone (this host keeps its own key list): add lines such as
       ssh-ed25519 AAAA... project
       ssh-ed25519 AAAA... project admin
     to $config_dir/keys (append "admin" after the repository name to make that
     key an admin, which may move a protected branch), then install
     deploy/sshd_config.example (no fourth argument) as
     /etc/ssh/sshd_config.d/arche.conf and reload sshd; do not run install-sshd.sh.
     That directory does not exist on every host, so the copy creates it with -D:
       sudo install -D -m 0644 deploy/sshd_config.example /etc/ssh/sshd_config.d/arche.conf
     (plain 'install -m 0644' stops with "cannot create regular file ...: No such
     file or directory" and installs nothing.)
   sshd keeps the first AuthorizedKeysCommand it obtains for
   "Match User foundry-arche", and 20-foundry-arche.conf sorts before
   arche.conf, so installing both leaves one key source silently unread.
   Every one of these files is only read when /etc/ssh/sshd_config has an
   Include line for /etc/ssh/sshd_config.d/ (install-sshd.sh checks that with
   sshd -T and refuses instead of reporting a working install).

2. Repositories live under $repos_root, which is recorded in
   $config_dir/repos-root: foundry-arche-authorized-keys reads it there because
   sshd does not pass the root to an AuthorizedKeysCommand. A repository must be
   initialised (arche init $repos_root/project) before a key can use it:
   foundry-arche-stdio reports a directory that is not a repository on the
   client and in the auth log (journalctl -t foundry-arche-stdio); a session
   whose arche serve exits non-zero leaves its status there too.
EOF

# Which of the two installs above can be walked on this host depends on a
# directory neither this script creates nor writes to: a main configuration whose
# Include pattern matches nothing is accepted by sshd, so "Include line present,
# no /etc/ssh/sshd_config.d" is a normal host state (RHEL/CentOS 7, Debian 9 ship
# no such directory), and a copy into it would fail with a shell-level "No such
# file or directory" that says nothing about the cause. install-sshd.sh creates
# it before writing; the standalone copy needs -D to do the same.
if [ ! -d /etc/ssh/sshd_config.d ]; then
    echo
    echo '/etc/ssh/sshd_config.d does not exist on this host yet, so both installs above have to'
    echo 'create it: install-sshd.sh does that itself (install -d -m 0755), and the standalone'
    echo 'copy does it with -D:'
    echo '  sudo install -D -m 0644 deploy/sshd_config.example /etc/ssh/sshd_config.d/arche.conf'
fi

if [ -n "$named_configs" ]; then
    echo
    echo 'sshd configuration naming foundry-arche-authorized-keys:'
    printf '%s\n' "$named_configs" | while IFS= read -r candidate; do
        # What the file serves is decided by the arguments after the command
        # path, and the key script has three shapes of them: %u %t %k (mapping
        # file), %u %t %k <file> (ready-made authorized_keys), and the old
        # %u %k <file> upgrade form, which cats that file directly. Reading only
        # for "%t" would report the old form as serving $config_dir/keys - the
        # opposite of what it does - and a line that is none of the three has no
        # known source at all.
        line=$(grep -E '^[[:space:]]*AuthorizedKeysCommand[[:space:]]+[^[:space:]]*foundry-arche-authorized-keys' "$candidate" | head -n 1)
        arguments=$(printf '%s\n' "$line" | sed -e 's/^[[:space:]]*AuthorizedKeysCommand[[:space:]]*//' -e 's/^[^[:space:]]*[[:space:]]*//')
        case "$arguments" in
            '%u %t %k')
                echo "  $candidate: %u %t %k - serves $config_dir/keys (the mapping file)"
                ;;
            '%u %t %k '*)
                echo "  $candidate: %u %t %k <authorized_keys> - serves the ready-made file ${arguments#%u %t %k }; $config_dir/keys is not read"
                ;;
            '%u %k '*)
                echo "  $candidate: old form %u %k <file> - the key script cats ${arguments#%u %k } directly; $config_dir/keys is not read. Rewrite it as %u %t %k"
                ;;
            '%u %k')
                echo "  $candidate: old form %u %k with no file - the key script refuses this call (no key blob, no file), so it serves no key at all; rewrite it as %u %t %k"
                ;;
            *)
                echo "  $candidate: '$arguments' is not an argument list the key script reads - it is not known to serve $config_dir/keys or any file; it should be %u %t %k"
                ;;
        esac
    done
    if [ "$named_count" -gt 1 ]; then
        echo 'warning: they all name the command, and sshd uses only the first AuthorizedKeysCommand'
        echo "it obtains for 'Match User foundry-arche': all but one key source above is never read."
        echo 'Keep exactly one of these files.'
    fi
    if [ "$effective_checked" = no ]; then
        echo 'warning: sshd -T is not available here, so it is not known which of these files sshd reads.'
    elif [ -z "$effective_command" ]; then
        echo 'warning: sshd -T reports no AuthorizedKeysCommand for foundry-arche, so sshd reads none of'
        echo 'these files: /etc/ssh/sshd_config may not Include /etc/ssh/sshd_config.d/*.conf. Until one'
        echo 'of them is part of the configuration, every SSH login for foundry-arche is refused.'
    else
        echo "sshd -T reports for foundry-arche: AuthorizedKeysCommand $effective_command"
    fi
elif [ "$effective_checked" = yes ] && [ -n "$effective_command" ]; then
    echo
    echo "sshd -T reports an AuthorizedKeysCommand for foundry-arche that no file here names: $effective_command"
elif [ "$effective_checked" = yes ]; then
    echo
    echo 'No sshd configuration names foundry-arche-authorized-keys yet: install one of the two above,'
    echo 'otherwise every SSH login for foundry-arche is refused.'
fi
