#!/bin/sh
# Install Arche SSH service files.
#
# Usage:
#   sudo ./install.sh /path/to/arche [repos-root]
#
# [repos-root] is the directory the repositories live in (default /srv/arche).
# It must be an absolute path (it is resolved to the real directory it names
# before it is used): it is recorded in /etc/arche/repos-root, which
# foundry-arche-authorized-keys reads in another process and another working
# directory to build the forced command, so the root install.sh names is the
# root agent logins get.
#
# The script does not modify sshd_config. Review and install
# sshd_config.example yourself.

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
# whatever directory that process runs in, and a quote or backslash cannot be
# carried in the command line sshd gives the account's shell. Both are refused
# where the operator can still change the argument.
case "$repos_root" in
    /*) ;;
    *)
        echo "repos-root must be an absolute path: $repos_root" >&2
        exit 64
        ;;
esac
case "$repos_root" in
    *\'*|*\"*|*\\*)
        echo "repos-root cannot contain a quote or backslash: $repos_root" >&2
        exit 64
        ;;
esac

# Keep the operator as owner when the repository root already exists under
# their home; the service account gets access through ACLs below.
install -d -m 2775 "$repos_root"
# Name the directory the servers will open, not the link used to reach it:
# every later reader of this value (the ACLs below, /etc/arche/repos-root, the
# forced command sshd builds from it) runs with its own working directory.
repos_root=$(cd "$repos_root" && pwd -P)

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
if [ ! -f "$config_dir/keys" ]; then
    install -m 0644 /dev/null "$config_dir/keys"
fi

# sshd starts AuthorizedKeysCommand with its own environment, so the root the
# forced command will use cannot be passed per login: record the root created
# here and let foundry-arche-authorized-keys read it back.
if [ -r "$config_dir/repos-root" ]; then
    recorded=$(cat "$config_dir/repos-root")
    # Compare the directory each path names, not the way it is spelled: an
    # earlier install may have recorded a link or an unnormalised path.
    if [ -n "$recorded" ] && [ -d "$recorded" ]; then
        recorded=$(cd "$recorded" && pwd -P)
    fi
    if [ "$recorded" != "$repos_root" ]; then
        echo "repository root moves from $recorded to $repos_root" >&2
        echo "(a repository root set through ARCHE_REPOS_ROOT in sshd's environment still wins)" >&2
    fi
fi
printf '%s\n' "$repos_root" > "$config_dir/repos-root"
chmod 0644 "$config_dir/repos-root"

if command -v setfacl >/dev/null 2>&1; then
    # The service account must be able to traverse the parent directories of
    # a repository root that lives under an operator's home directory.
    parent=$(dirname "$repos_root")
    while [ -n "$parent" ] && [ "$parent" != "/" ]; do
        setfacl -m "u:$service_user:--x" "$parent" 2>/dev/null || true
        parent=$(dirname "$parent")
    done
    setfacl -m "u:$service_user:rwx" "$repos_root"
    find "$repos_root" -type d -exec setfacl -m "u:$service_user:rwx" {} +
    find "$repos_root" -type f -exec setfacl -m "u:$service_user:rw" {} +
    # New repositories and object files are written by the control plane, so
    # carry the service account ACL through the directory defaults.
    find "$repos_root" -type d -exec setfacl -d -m "u:$service_user:rwX" {} +
fi

cat <<EOF
Installed Arche SSH service.

1. Add public keys and repositories to $config_dir/keys:
     ssh-ed25519 AAAA... project
     ssh-ed25519 AAAA... project admin
   Append "admin" after the repository name to make that key an admin (it may
   move a protected branch); leave it out for a normal client key.

2. Review deploy/sshd_config.example, install it under
   /etc/ssh/sshd_config.d/, and reload sshd.

3. Repositories live under $repos_root, which is recorded in
   $config_dir/repos-root: foundry-arche-authorized-keys reads it there because
   sshd does not pass the root to an AuthorizedKeysCommand. A repository must be
   initialised (arche init $repos_root/project) before a key can use it:
   foundry-arche-stdio reports a directory that is not a repository on the
   client and in the auth log.
EOF
