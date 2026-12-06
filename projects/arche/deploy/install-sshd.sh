#!/bin/sh
# Install the sshd drop-in that exposes the Arche service account.
#
# Usage:
#   sudo ./install-sshd.sh <authorized_keys> [command-user]
#
# <authorized_keys> is the control-plane-owned file generated under
# ~/.fornax/arche-sshd/authorized_keys. It has to be that file itself - a regular
# file, not the directory that holds it - because AuthorizedKeysCommand reads it
# with cat: a directory passes a readability test and then makes cat fail with the
# daemon discarding its stderr, so the install would report success while every
# key fails to load and no auth log line is written. The control plane creates that
# file when it starts (even while no key is registered), so on a host that has
# never run it neither the file nor the ~/.fornax/arche-sshd directory holding it
# exists yet: start the control plane once, or create the file empty as the
# operator with `install -D -m 0644 /dev/null <path>` (D creates that directory
# with the 0755 the control plane gives it, while 0644 keeps the file readable by
# [command-user]; a root-owned 0600 file would not be), before installing (the
# script says so and stops otherwise).
# sshd's AuthorizedKeysCommand runs as [command-user], which defaults to the sudo
# caller and must be able to read the file. The Arche server itself still runs as
# fornax-arche.
#
# This is the Fornax deployment: the file is passed as the fourth argument, so
# fornax-arche-authorized-keys serves it as-is and /etc/arche/keys is not read.
# A host that keeps its own key list in /etc/arche/keys installs
# sshd_config.example (no fourth argument) instead. The script refuses to run
# when another sshd configuration already names the command, because sshd uses
# only the first AuthorizedKeysCommand it obtains for a Match block.
#
# The drop-in is only read when /etc/ssh/sshd_config Includes sshd_config.d/*.conf;
# the script asks sshd for the effective configuration (sshd -T -C
# user=fornax-arche) after writing the file, and removes it again instead of
# reporting a working install when sshd would not use it. The same accounting
# covers the two steps before that check: a write that fails leaves nothing at
# $config, and a configuration sshd -t rejects (the check covers every file sshd
# reads, this run's drop-in included) puts back the drop-in that was at that path
# before the run - or removes the file and the directory this run created - then
# exits 65 with the reason named rather than with sshd's own status.

set -eu

# "Which files name the key command" and "which command sshd uses" are answered
# in one place, shared with install.sh (deploy/sshd-report.sh): this script
# refuses to install a second key source because of the first answer and verifies
# its own drop-in with the second.
deploy_dir=$(dirname "$0")
. "$deploy_dir/sshd-report.sh"

authorized_keys=${1:-}
command_user=${2:-${SUDO_USER:-nobody}}
# The sshd drop-in directory. `install.sh` calls its own `/etc/arche` directory
# `arche_config_dir`, so this one is named for what it holds.
sshd_config_dir=/etc/ssh/sshd_config.d
config=$sshd_config_dir/20-fornax-arche.conf
main_config=/etc/ssh/sshd_config

if [ -z "$authorized_keys" ]; then
    echo "usage: $0 <authorized_keys> [command-user]" >&2
    exit 64
fi
if [ "$(id -u)" -ne 0 ]; then
    echo "install-sshd.sh must run as root" >&2
    exit 77
fi
# The file goes into sshd's AuthorizedKeysCommand line unchanged (sshd splits it
# on whitespace and runs it from its own working directory), so it has to be an
# absolute path that can be written as one argument - otherwise the drop-in names
# a different file, or the line is split/closed early and this key source breaks
# without anything saying so.
case "$authorized_keys" in
    *[[:space:]]*|*\'*|*\"*|*\\*)
        echo "authorized_keys cannot be written into an AuthorizedKeysCommand line:" >&2
        echo "its path contains whitespace, a quote or a backslash: $authorized_keys" >&2
        exit 64
        ;;
esac
case "$authorized_keys" in
    /*) ;;
    *)
        echo "authorized_keys must be an absolute path: $authorized_keys" >&2
        echo "sshd starts the command from its own working directory, so a relative path names another file" >&2
        exit 64
        ;;
esac
# Being spellable into that line is not enough: the value also has to name the
# authorized_keys file itself. `test -r` is true for a directory, so with a
# directory (the sibling of `authorized_keys` in ~/.fornax/arche-sshd, or the
# directory itself when the trailing /authorized_keys is left off) everything
# above and the sshd -T comparison below pass - it compares the argument string,
# and that string is spelled as intended - the install reports success, and at
# login time `exec /bin/cat <dir>` exits non-zero with its stderr dropped by the
# daemon: sshd gets an empty key list, the client only sees "Permission denied
# (publickey)", and no line reaches the auth log. The argument is therefore
# judged for being a regular file here, next to the spelling checks.
if [ -d "$authorized_keys" ]; then
    echo "authorized_keys is a directory, not the file itself: $authorized_keys" >&2
    echo "AuthorizedKeysCommand reads this path with cat, which refuses a directory and whose" >&2
    echo "message sshd discards: pass the file it contains, e.g. $authorized_keys/authorized_keys" >&2
    exit 64
fi
if [ ! -f "$authorized_keys" ]; then
    # Two different states reach this point and they need different fixes. The
    # path may name something that is not a regular file - or the file may not
    # have been created yet, which is the normal state of a first install: this
    # file is the control plane's, written at every start
    # (services/control-plane/src/main.rs calls refresh_authorized_keys() ->
    # write_authorized_keys() -> write_atomic, even while no key is registered
    # yet), so on a fresh host it exists only after the control plane has run
    # once. Reporting that as "the fourth argument has to name the file itself"
    # would send the operator to fix a path that is exactly the documented one.
    if [ -e "$authorized_keys" ] || [ -L "$authorized_keys" ]; then
        echo "authorized_keys is not a regular file: $authorized_keys" >&2
        echo "the fourth argument has to name the control-plane authorized_keys file itself," >&2
        echo "which the control plane writes as a regular file" >&2
        exit 64
    fi
    echo "authorized_keys does not exist yet: $authorized_keys" >&2
    echo "that file belongs to the control plane, which writes it when it starts (even while it" >&2
    echo "holds no key yet) under the operator's ~/.fornax/arche-sshd: start the control plane" >&2
    echo "once and re-run this script." >&2
    echo "To get past this before the control plane has ever run, create the file empty the way the" >&2
    echo "control plane would - as the account that owns that directory, readable by all 0644, not" >&2
    echo "root-owned 0600, because the check below reads it as $command_user:" >&2
    echo "  install -D -m 0644 /dev/null $authorized_keys   # as the operator, without sudo" >&2
    echo "That directory is the control plane's too (it creates it 0755 before writing the file), so" >&2
    echo "on a host that has never run the control plane it does not exist either: plain 'install -m" >&2
    echo "0644' would only report 'cannot create regular file ...: No such file or directory' and" >&2
    echo "create nothing, while -D creates the missing directory on the way." >&2
    echo "then re-run this script: the checks below (is it the file itself, can the command user" >&2
    echo "read it) need the file to exist, while sshd reads it by name at every login." >&2
    exit 64
fi
if [ ! -r "$authorized_keys" ]; then
    echo "cannot read authorized_keys: $authorized_keys" >&2
    exit 66
fi
if ! runuser -u "$command_user" -- test -r "$authorized_keys"; then
    echo "user $command_user cannot read $authorized_keys" >&2
    echo "that account runs AuthorizedKeysCommand, so either name one that can read this file (e.g. the" >&2
    echo "operator account), or fix the file: the control plane writes it 0644, while one created empty" >&2
    echo "by root with mode 0600 is readable by root only" >&2
    exit 77
fi

# sshd keeps the first value it obtains for a keyword inside a Match block, so a
# second AuthorizedKeysCommand for "Match User fornax-arche" is never used and
# the key source it names is dead from then on - while looking configured. This
# directory ships both forms (this file hands sshd the control-plane
# authorized_keys; sshd_config.example serves /etc/arche/keys), and which one
# wins would depend on the file names, so installing this next to another one is
# refused instead of chosen silently.
named_configs=$(sshd_named_configs "$main_config" "$sshd_config_dir")
# A here-document, not a pipe: the loop has to `exit` this script, and every
# command in a pipeline runs in a subshell of its own.
while IFS= read -r other; do
    if [ -z "$other" ] || [ "$other" = "$config" ]; then
        continue
    fi
    echo "$other already configures fornax-arche-authorized-keys." >&2
    echo "sshd only uses the first AuthorizedKeysCommand it obtains for 'Match User fornax-arche'," >&2
    echo "so installing $config next to it would leave one of the two key sources unread." >&2
    # What has to go is the AuthorizedKeysCommand (and the Match block it
    # sits in), not the file that carries it: a drop-in exists for this one
    # purpose, while /etc/ssh/sshd_config is the host's main configuration -
    # removing that file would leave sshd with no configuration at all once
    # it is asked to reload.
    case "$other" in
        "$main_config")
            echo "This is sshd's main configuration: delete or comment out only the AuthorizedKeysCommand line" >&2
            echo "you added there (and the rest of that 'Match User fornax-arche' block, if you added it)," >&2
            echo "keep the rest of the file - including its 'Include $sshd_config_dir/*.conf' line -" >&2
            echo "and re-run this script." >&2
            ;;
        *)
            echo "This is a drop-in: remove that file (and the key list it serves), then re-run this script." >&2
            ;;
    esac
    echo "(/etc/arche/keys is served only by the configuration without the fourth argument.)" >&2
    exit 65
done <<EOF
$named_configs
EOF

# $sshd_config_dir has been used as a name until here ($config, the glob above,
# includes_drop_in_dir); writing the drop-in is the first thing that needs it to
# be a directory. A main configuration with an Include line whose glob matches
# nothing is accepted by sshd - include patterns that match no file are not an
# error and sshd -t passes - so "the Include line is there, the directory is not"
# is a reachable host state: packages on several distributions (RHEL/CentOS 7,
# Debian 9) ship no sshd_config.d. Without this judgement the redirection below
# would fail with a bare shell-level "No such file or directory", dash would leave
# on `set -eu` with an exit code that is none of this script's, and the sshd -T
# check and diagnostics further down - the part that decides whether sshd reads
# the file at all - would never run. The directory is therefore created (0755, the
# mode sshd's own directory has) and a path that exists as anything else is named
# instead of being written through.
created_sshd_config_dir=no
if [ ! -d "$sshd_config_dir" ]; then
    if [ -e "$sshd_config_dir" ] || [ -L "$sshd_config_dir" ]; then
        echo "$sshd_config_dir exists but is not a directory, so no drop-in can be installed there" >&2
        echo "that path has to be the directory sshd reads drop-ins from: move whatever is at it" >&2
        echo "aside, create the directory, and re-run this script (the main configuration also needs" >&2
        echo "an 'Include $sshd_config_dir/*.conf' line for sshd to read what is put in it)" >&2
        exit 65
    fi
    install -d -m 0755 "$sshd_config_dir"
    created_sshd_config_dir=yes
fi

# Two states from here on are as failure-prone as the checks above and have to be
# accounted for the same way: a write that fails must not leave (or truncate) a
# drop-in, and a configuration sshd -t rejects must not be left behind - the next
# `systemctl reload sshd` would fail and take the host's SSH channel with it. The
# file is therefore written under a temporary name, which the Include glob does
# not pick up (it matches *.conf), and a drop-in already at $config is moved
# aside until sshd -t accepts the new content. Every failure below puts back what
# was there before this run and says what it did.
config_tmp=$config.new-$$
config_previous=
if [ -e "$config" ] || [ -L "$config" ]; then
    config_previous=$config.previous-$$
fi

# The drop-in directory is this run's own creation only when it did not exist
# before; an empty one is removed again so that a failed install leaves the host
# exactly as it was found, and says so.
remove_created_sshd_config_dir() {
    if [ "$created_sshd_config_dir" = yes ]; then
        rmdir "$sshd_config_dir" 2>/dev/null || true
        echo "$sshd_config_dir did not exist before this run and has been removed again (nothing was left in it)." >&2
    fi
}

# Put back what was at $config before this run: the drop-in that was there, or
# nothing - plus the directory, when this run created it and nothing else has
# been put in it. It says which of the two it did.
restore_drop_in() {
    if [ -n "$config_previous" ]; then
        rm -f "$config"
        if mv -f "$config_previous" "$config" 2>/dev/null; then
            echo "$config holds the drop-in that was there before this run again." >&2
        else
            echo "the drop-in that was at $config before this run could not be moved back to it;" >&2
            echo "it is at $config_previous." >&2
        fi
        return 0
    fi
    rm -f "$config"
    echo "$config was written by this run and has been removed again." >&2
    remove_created_sshd_config_dir
    return 0
}

if ! cat > "$config_tmp" <<EOF
# Managed by Arche's arche sshd installer.
#
# Every key in the control-plane file carries a per-repository forced command
# that runs /usr/local/bin/fornax-arche-stdio. Do not set ForceCommand here:
# it would override that per-key command.
Match User fornax-arche
    AuthorizedKeysCommand /usr/local/bin/fornax-arche-authorized-keys %u %t %k $authorized_keys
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
then
    rm -f "$config_tmp"
    echo "cannot write $config_tmp, so nothing was written to $config:" >&2
    echo "check that $sshd_config_dir is writable and that its filesystem is not full or mounted read-only," >&2
    echo "then re-run this script. The configuration sshd reads is unchanged at this point." >&2
    remove_created_sshd_config_dir
    exit 65
fi
if ! chmod 0644 "$config_tmp"; then
    rm -f "$config_tmp"
    echo "cannot make $config_tmp readable (chmod 0644 failed), so nothing was written to $config" >&2
    remove_created_sshd_config_dir
    exit 65
fi
if [ -n "$config_previous" ]; then
    if ! mv -f "$config" "$config_previous"; then
        rm -f "$config_tmp"
        echo "cannot move the drop-in that is already at $config aside, so it could not be moved back if" >&2
        echo "this run failed; move it out of $sshd_config_dir yourself and re-run this script" >&2
        exit 65
    fi
fi
if ! mv -f "$config_tmp" "$config"; then
    rm -f "$config_tmp"
    echo "cannot put the new drop-in at $config" >&2
    restore_drop_in
    echo "sshd has not been reloaded." >&2
    exit 65
fi

# sshd -t parses every file sshd reads, the drop-in written above included, so it
# is also the check that decides whether the content this run wrote is usable
# here - an older sshd may not know one of the keywords above. A host left with a
# drop-in sshd rejects can no longer reload or restart sshd, and `set -eu` would
# otherwise end this script with sshd's own status and no word about what it left
# behind. The file (or the one it replaced) and the directory this run created
# are therefore backed out, and the exit status is this script's 65.
if ! sshd_t_output=$(sshd -t 2>&1); then
    echo "sshd rejects the configuration that now includes $config (sshd -t failed):" >&2
    printf '%s\n' "$sshd_t_output" >&2
    echo "the check covers every file sshd reads, so the error above may name this run's drop-in or" >&2
    echo "another file in the configuration." >&2
    restore_drop_in
    echo "sshd has not been reloaded. Fix the error above and re-run this script." >&2
    exit 65
fi

# sshd -t parses /etc/ssh/sshd_config and the files that file Includes. A drop-in
# under sshd_config.d is part of the configuration only when the main file has an
# Include line for that directory: on a host without it this file is not read at
# all - sshd -t would not even notice a syntax error in it - and the reload below
# still succeeds. Announcing "installed and reloaded" there would be a claim
# nothing supports: both key sources are in fact dead, the client only gets
# "Permission denied (publickey)", and the operator has two messages saying the
# install worked.
#
# So the configuration sshd would actually use for the service account is read
# back (sshd -T applies the Match blocks and the Include order), and the drop-in
# is removed again when it is not the AuthorizedKeysCommand sshd reports.
#
# Does the main configuration pull in the drop-in directory at all? The path may
# be spelled absolutely or relative to /etc/ssh (sshd resolves a relative Include
# against its configuration directory), so both spellings count.
includes_drop_in_dir() {
    drop_in_name=$(basename "$sshd_config_dir")
    grep -Eq "^[[:space:]]*Include[[:space:]]+([^[:space:]#]+[[:space:]]+)*($sshd_config_dir/\\*\\.conf|$drop_in_name/\\*\\.conf)([[:space:]]|\$)" "$main_config" 2>/dev/null
}
expected="/usr/local/bin/fornax-arche-authorized-keys %u %t %k $authorized_keys"
if ! sshd_dump=$(sshd_effective_dump fornax-arche 2>&1); then
    echo "cannot check which configuration sshd would use: sshd -T failed:" >&2
    printf '%s\n' "$sshd_dump" >&2
    echo "$config is left in place, but nothing below this script supports that sshd reads it." >&2
    if [ "$created_sshd_config_dir" = yes ]; then
        echo "$sshd_config_dir did not exist before this run and was created to hold that file." >&2
    fi
    if [ -n "$config_previous" ]; then
        # sshd -t above accepted the new content, so it is left in place; the copy
        # of the drop-in it replaced is no longer needed.
        rm -f "$config_previous"
        echo "the drop-in that was at $config before this run has been replaced by this run's content" >&2
        echo "(sshd -t accepted it above)." >&2
    fi
    echo "sshd has not been reloaded. Check it with:" >&2
    echo "  sshd -T -C user=fornax-arche,host=localhost,addr=127.0.0.1 | grep '^authorizedkeyscommand'" >&2
    exit 65
fi
effective=$(printf '%s\n' "$sshd_dump" | sshd_effective_command)
if [ "$effective" != "$expected" ]; then
    echo "$config is not the AuthorizedKeysCommand sshd uses for fornax-arche:" >&2
    echo "  the drop-in names: $expected" >&2
    echo "  sshd reports:      ${effective:-<nothing>}" >&2
    if includes_drop_in_dir; then
        echo "The main configuration does Include $sshd_config_dir, so sshd read a configuration for that Match" >&2
        echo "block without using this file: check where the Include line sits (it is not applied inside a" >&2
        echo "'Match' block) and whether another file sets AuthorizedKeysCommand first." >&2
    else
        echo "$main_config has no 'Include $sshd_config_dir/*.conf' line, so sshd does not" >&2
        echo "read $config at all (sshd -t does not look at it either). Add that Include line to the main" >&2
        echo "configuration, before any 'Match' block, and re-run this script." >&2
    fi
    restore_drop_in
    echo "sshd has not been reloaded." >&2
    exit 65
fi

if systemctl list-unit-files | grep -q '^ssh\.service'; then
    systemctl reload ssh
else
    systemctl reload sshd
fi

# The new content is in place and sshd -t accepted it, so the drop-in it replaced
# is no longer needed.
rm -f "$config_previous"

if [ "$created_sshd_config_dir" = yes ]; then
    echo "Created $sshd_config_dir (it did not exist; sshd -T above shows sshd reads the file from it)."
fi
echo "Installed $config and reloaded sshd."
echo "sshd reports this for fornax-arche: AuthorizedKeysCommand $expected"
echo "Keys come from $authorized_keys now; /etc/arche/keys is not read on this host."
