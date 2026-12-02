#!/bin/sh
# Install the sshd drop-in that exposes the Arche service account.
#
# Usage:
#   sudo ./install-sshd.sh <authorized_keys> [command-user]
#
# <authorized_keys> is the control-plane-owned file generated under
# ~/.foundry/arche-sshd/authorized_keys. sshd's AuthorizedKeysCommand runs as
# [command-user], which defaults to the sudo caller and must be able to read
# the file. The Arche server itself still runs as foundry-arche.
#
# This is the Foundry deployment: the file is passed as the fourth argument, so
# foundry-arche-authorized-keys serves it as-is and /etc/arche/keys is not read.
# A host that keeps its own key list in /etc/arche/keys installs
# sshd_config.example (no fourth argument) instead. The script refuses to run
# when another sshd configuration already names the command, because sshd uses
# only the first AuthorizedKeysCommand it obtains for a Match block.

set -eu

authorized_keys=${1:-}
command_user=${2:-${SUDO_USER:-nobody}}
config=/etc/ssh/sshd_config.d/20-foundry-arche.conf

if [ -z "$authorized_keys" ]; then
    echo "usage: $0 <authorized_keys> [command-user]" >&2
    exit 64
fi
if [ "$(id -u)" -ne 0 ]; then
    echo "install-sshd.sh must run as root" >&2
    exit 77
fi
if [ ! -r "$authorized_keys" ]; then
    echo "cannot read authorized_keys: $authorized_keys" >&2
    exit 66
fi
if ! runuser -u "$command_user" -- test -r "$authorized_keys"; then
    echo "user $command_user cannot read $authorized_keys" >&2
    echo "choose a command user that can, e.g. the operator account" >&2
    exit 77
fi

# sshd keeps the first value it obtains for a keyword inside a Match block, so a
# second AuthorizedKeysCommand for "Match User foundry-arche" is never used and
# the key source it names is dead from then on - while looking configured. This
# directory ships both forms (this file hands sshd the control-plane
# authorized_keys; sshd_config.example serves /etc/arche/keys), and which one
# wins would depend on the file names, so installing this next to another one is
# refused instead of chosen silently.
for other in /etc/ssh/sshd_config /etc/ssh/sshd_config.d/*.conf; do
    if [ "$other" = "$config" ]; then
        continue
    fi
    if [ ! -r "$other" ]; then
        continue
    fi
    if grep -Eq '^[[:space:]]*AuthorizedKeysCommand[[:space:]]+[^[:space:]]*foundry-arche-authorized-keys' "$other" 2>/dev/null; then
        echo "$other already configures foundry-arche-authorized-keys." >&2
        echo "sshd only uses the first AuthorizedKeysCommand it obtains for 'Match User foundry-arche'," >&2
        echo "so installing $config next to it would leave one of the two key sources unread." >&2
        echo "Keep exactly one: remove $other (and the key list it serves), then re-run this script." >&2
        echo "(/etc/arche/keys is served only by the configuration without the fourth argument.)" >&2
        exit 65
    fi
done

cat > "$config" <<EOF
# Managed by Arche's arche sshd installer.
#
# Every key in the control-plane file carries a per-repository forced command
# that runs /usr/local/bin/foundry-arche-stdio. Do not set ForceCommand here:
# it would override that per-key command.
Match User foundry-arche
    AuthorizedKeysCommand /usr/local/bin/foundry-arche-authorized-keys %u %t %k $authorized_keys
    AuthorizedKeysCommandUser $command_user
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    PermitTTY no
    AllowTcpForwarding no
    AllowAgentForwarding no
    X11Forwarding no
    PermitTunnel no
Match all
EOF

chmod 0644 "$config"

sshd -t
if systemctl list-unit-files | grep -q '^ssh\.service'; then
    systemctl reload ssh
else
    systemctl reload sshd
fi

echo "Installed $config and reloaded sshd."
echo "Keys come from $authorized_keys now; /etc/arche/keys is not read on this host."
