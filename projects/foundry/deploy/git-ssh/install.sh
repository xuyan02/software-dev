#!/bin/sh
# Install the Fornax Git SSH service account, forced command and dynamic
# AuthorizedKeysCommand.
#
# Usage:
#   sudo ./install.sh <repos-root>
#
# There is no authorized_keys file. sshd calls
# /usr/local/bin/fornax-git-authorized-key, which reads active agent keys from
# Postgres on every authentication.

set -eu

repos_root=${1:-}
service_user=fornax
operator=${SUDO_USER:-$(id -un)}
config=/etc/ssh/sshd_config.d/20-fornax-git.conf
db_url_file=/etc/fornax/git-db-url
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
workspace=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)

if [ -z "$repos_root" ]; then
    echo "usage: $0 <repos-root>" >&2
    exit 64
fi
if [ "$(id -u)" -ne 0 ]; then
    echo "install.sh must run as root" >&2
    exit 77
fi

if ! id "$service_user" >/dev/null 2>&1; then
    useradd --system --user-group --home-dir /srv/git --shell /bin/sh \
        "$service_user"
fi
usermod --shell /bin/sh "$service_user"
install -d -m 0755 -o "$service_user" -g "$(id -gn "$service_user")" /srv/git

install -d -m 0755 /usr/local/bin
install -m 0755 "$script_dir/fornax-git-ssh" /usr/local/bin/fornax-git-ssh

helper=
for candidate in \
    "$workspace/target/release/fornax-git-authorized-key" \
    "$workspace/target/debug/fornax-git-authorized-key"
do
    if [ -x "$candidate" ]; then
        helper=$candidate
        break
    fi
done
if [ -z "$helper" ]; then
    echo "fornax-git-authorized-key is not built" >&2
    echo "run: cargo build -p foundry-control-plane --bin fornax-git-authorized-key" >&2
    exit 66
fi
install -m 0755 "$helper" /usr/local/bin/fornax-git-authorized-key

operator_home=$(getent passwd "$operator" | cut -d: -f6)
foundry_config="$operator_home/.foundry/foundry.toml"
database_url=$(sed -n \
    's/^[[:space:]]*database_url[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' \
    "$foundry_config" | head -n 1)
if [ -z "$database_url" ]; then
    echo "cannot read database_url from $foundry_config" >&2
    exit 66
fi
install -d -m 0750 -o root -g "$service_user" /etc/fornax
printf '%s\n' "$database_url" > "$db_url_file"
chown root:"$service_user" "$db_url_file"
chmod 0640 "$db_url_file"

if [ ! -d "$repos_root" ]; then
    install -d -m 2775 -o "$operator" -g "$(id -gn "$operator")" "$repos_root"
fi

if command -v setfacl >/dev/null 2>&1; then
    parent=$(dirname "$repos_root")
    while [ -n "$parent" ] && [ "$parent" != "/" ]; do
        setfacl -m "u:$service_user:--x" "$parent" 2>/dev/null || true
        parent=$(dirname "$parent")
    done
    find "$repos_root" -type d -exec setfacl -m "u:$service_user:rwx" {} +
    find "$repos_root" -type f -exec setfacl -m "u:$service_user:rw" {} +
    find "$repos_root" -type d -exec setfacl -d -m "u:$service_user:rwX" {} +
fi

if ! runuser -u "$service_user" -- test -r "$db_url_file"; then
    echo "user $service_user cannot read $db_url_file" >&2
    exit 77
fi

cat > "$config" <<EOF
# Managed by Fornax's Git SSH installer.
#
# There is no authorized_keys file. sshd queries Postgres for active agent
# keys on every authentication; the forced command receives the repository
# root and account ID.
Match User $service_user
    AuthorizedKeysFile none
    AuthorizedKeysCommand /usr/local/bin/fornax-git-authorized-key $repos_root
    AuthorizedKeysCommandUser $service_user
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    PermitTTY no
    AllowTcpForwarding no
    AllowAgentForwarding no
    X11Forwarding no
    PermitTunnel no
    AcceptEnv GIT_PROTOCOL
Match all
EOF

chmod 0644 "$config"
sshd -t
if systemctl list-unit-files | grep -q '^ssh\.service'; then
    systemctl reload ssh
else
    systemctl reload sshd
fi

echo "Installed Fornax Git SSH service on $repos_root."
echo "Agents use: $service_user@<host>:<project-id>.git"
