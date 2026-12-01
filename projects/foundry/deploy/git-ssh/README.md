# Fornax Git SSH service

Fornax hosts one bare Git repository per project under the Git gateway root
(fixed at `~/.foundry/git`). Agents use the
same repository over SSH:

```text
fornax@<host>:<project-id>.git
```

Each agent account gets its own key pair. The control plane stores the encrypted
private key in Postgres.

There is no generated `authorized_keys` file. sshd calls
`/usr/local/bin/fornax-git-authorized-key`, which reads the active agent keys
from Postgres on every authentication and emits the per-key forced command.

## Install

Build the helper first:

```bash
cargo build -p foundry-control-plane --bin fornax-git-authorized-key
```

Then install:

```bash
sudo ./install.sh /home/<operator>/.foundry/git
```

The installer:

1. creates the `fornax` service account if missing;
2. installs `/usr/local/bin/fornax-git-ssh`;
3. installs `/usr/local/bin/fornax-git-authorized-key`;
4. writes `/etc/fornax/git-db-url` from the operator's Foundry config;
5. grants `fornax` ACL access to the repository root;
6. writes `/etc/ssh/sshd_config.d/20-fornax-git.conf`;
7. reloads sshd.

## Agent credentials

Agentd fetches the key from Fornax when it creates the shell and installs:

```text
/run/foundry/git_key
/run/foundry/git_key.pub
/run/foundry/git_known_hosts
/run/foundry/git_url
```

It also writes a `# >>> fornax-git` block into `~/.ssh/config`.

## Pushes

SSH pushes may update `refs/heads/*`. Pushes over the HTTP Git gateway keep the
existing `refs/for/*` merge-request behavior. The shared `pre-receive` hook
distinguishes the two paths by `FORNAX_GIT_SSH=1`.
