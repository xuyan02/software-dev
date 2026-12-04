//! Per-agent SSH credentials for Arche design repositories.
//!
//! Public keys, encrypted private keys and revocation state live in Postgres.
//! The AES-GCM master key stays outside the database in
//! `~/.foundry/arche-key-master`. The host sshd reads only the generated
//! `authorized_keys` through `AuthorizedKeysCommand`; each key is restricted to
//! `foundry-arche-stdio`, which validates the repo against that agent's
//! allowlist.

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::{PgPool, Row};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;

const FORCED_COMMAND: &str = "/usr/local/bin/foundry-arche-stdio";
/// The host's list of accounts whose Arche SSH key is the admin (`write_authorized_keys`).
const ADMINS_FILE: &str = "admins";
const DEFAULT_HOST_KEY_FILES: &[&str] = &[
    "/etc/ssh/ssh_host_ed25519_key.pub",
    "/etc/ssh/ssh_host_ecdsa_key.pub",
    "/etc/ssh/ssh_host_rsa_key.pub",
];
const NONCE_LEN: usize = 12;

#[derive(Debug, Clone)]
pub struct ArcheSshCredential {
    pub url: String,
    pub private_key: String,
    pub known_hosts: String,
}

pub struct ArcheSsh {
    server_root: PathBuf,
    base: String,
    repos_root: PathBuf,
    pool: PgPool,
    master: [u8; 32],
    lock: Mutex<()>,
}

impl ArcheSsh {
    pub fn new(
        foundry_dir: &Path,
        base: impl Into<String>,
        repos_root: PathBuf,
        pool: PgPool,
    ) -> Result<Self, String> {
        let server_root = foundry_dir.join("arche-sshd");
        ensure_dir(&server_root, 0o755)?;
        ensure_dir(&server_root.join("allowlists"), 0o755)?;
        let master = load_master_key(foundry_dir)?;
        Ok(Self {
            server_root,
            base: base.into().trim_end_matches('/').to_string(),
            repos_root: absolute_path(repos_root),
            pool,
            master,
            lock: Mutex::new(()),
        })
    }

    /// Rewrite the host sshd key file from the database. Called at startup so
    /// keys issued before a deployment change pick up the current forced
    /// command without waiting for the next credential request.
    pub async fn refresh_authorized_keys(&self) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.write_authorized_keys().await
    }

    pub async fn credential(
        &self,
        account_id: Uuid,
        repo: &str,
    ) -> Result<ArcheSshCredential, String> {
        let _guard = self.lock.lock().await;
        // A revoked key must not be silently replaced by a fresh one: the
        // account is not allowed to reach the design space until an operator
        // issues access again explicitly.
        let revoked: Option<bool> = sqlx::query_scalar(
            "select revoked_at is not null from agent_arche_keys where account_id = $1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| format!("load agent SSH key state: {error}"))?;
        if revoked == Some(true) {
            return Err(
                "Arche SSH access for this account was revoked; issue a new key explicitly"
                    .to_string(),
            );
        }
        let mut changed = false;
        let private_key = match self.load_key(account_id).await? {
            Some(private_key) => private_key,
            None => {
                changed = true;
                // `ssh-keygen` is a child process: run it where blocking calls belong instead of
                // on the runtime worker this task sits on. The credential mutex is held across it
                // either way, so nothing queues behind it that did not already.
                let (public_key, private_key) =
                    tokio::task::spawn_blocking(move || generate_keypair(account_id))
                        .await
                        .map_err(|error| format!("generate agent SSH key: {error}"))??;
                let fingerprint = fingerprint(&public_key);
                let sealed = self.seal(private_key.as_bytes())?;
                sqlx::query(
                    "insert into agent_arche_keys \
                     (account_id, public_key, private_key_ciphertext, fingerprint) \
                     values ($1, $2, $3, $4) \
                     on conflict (account_id) do update set \
                     public_key = excluded.public_key, \
                     private_key_ciphertext = excluded.private_key_ciphertext, \
                     fingerprint = excluded.fingerprint, \
                     created_at = now(), revoked_at = null",
                )
                .bind(account_id)
                .bind(&public_key)
                .bind(&sealed)
                .bind(&fingerprint)
                .execute(&self.pool)
                .await
                .map_err(|error| format!("store agent SSH key: {error}"))?;
                private_key
            }
        };
        changed |= self.write_allowlist(account_id, repo)?;
        // Rewriting the host key file is only needed when this request changed what it says.
        // It reads every key row, stats every repository and rewrites the file, and every agent
        // that starts a shell asks for a credential: doing it unconditionally made one file
        // rewrite per agent per start, all of them inside the one credential lock.
        if changed {
            self.write_authorized_keys().await?;
        }
        Ok(ArcheSshCredential {
            url: format!("{}/{repo}", self.base),
            private_key,
            known_hosts: self.known_hosts()?,
        })
    }

    pub async fn revoke_account(&self, account_id: Uuid) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        let allowlist = self
            .server_root
            .join("allowlists")
            .join(account_id.to_string());
        match fs::remove_file(&allowlist) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("remove allowlist: {error}")),
        }
        // Record the revocation, otherwise the next `credential` call re-issues
        // a key for the account (`load_key` only filtered the column that nothing
        // ever wrote) and the allowlist comes back with it.
        sqlx::query(
            "update agent_arche_keys set revoked_at = now() \
             where account_id = $1 and revoked_at is null",
        )
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(|error| format!("revoke agent SSH key: {error}"))?;
        self.write_authorized_keys().await
    }

    async fn load_key(&self, account_id: Uuid) -> Result<Option<String>, String> {
        let row = sqlx::query(
            "select private_key_ciphertext from agent_arche_keys \
             where account_id = $1 and revoked_at is null",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| format!("load agent SSH key: {error}"))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let sealed: Vec<u8> = row
            .try_get("private_key_ciphertext")
            .map_err(|error| format!("read agent SSH key: {error}"))?;
        Ok(Some(self.open(&sealed)?))
    }

    async fn write_authorized_keys(&self) -> Result<(), String> {
        let rows = sqlx::query(
            "select account_id, public_key from agent_arche_keys \
             where revoked_at is null order by account_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|error| format!("list agent SSH keys: {error}"))?;
        let mut keys = Vec::with_capacity(rows.len());
        for row in rows {
            let account_id: Uuid = row
                .try_get("account_id")
                .map_err(|error| format!("read agent account: {error}"))?;
            let public_key: String = row
                .try_get("public_key")
                .map_err(|error| format!("read agent public key: {error}"))?;
            keys.push((account_id, public_key));
        }
        // Rendering the file reads one allowlist and stats one repository per key, and then
        // rewrites the file: file work, so it belongs on a blocking thread rather than on the
        // runtime worker that is also serving HTTP and the scheduler.
        let server_root = self.server_root.clone();
        let repos_root = self.repos_root.clone();
        tokio::task::spawn_blocking(move || {
            render_authorized_keys(&server_root, &repos_root, &keys)
        })
        .await
        .map_err(|error| format!("write authorized_keys: {error}"))?
    }

    /// Record which repository this account may reach. The answer says whether the file
    /// changed, which is what decides if the host key file has to be rewritten.
    fn write_allowlist(&self, account_id: Uuid, repo: &str) -> Result<bool, String> {
        let path = self
            .server_root
            .join("allowlists")
            .join(account_id.to_string());
        let wanted = format!("{repo}\n");
        if fs::read_to_string(&path).is_ok_and(|current| current == wanted) {
            return Ok(false);
        }
        write_atomic(&path, wanted.as_bytes())?;
        set_mode(&path, 0o644)?;
        Ok(true)
    }

    fn known_hosts(&self) -> Result<String, String> {
        let (host, port) = parse_base(&self.base)?;
        let host = if port == 22 {
            host
        } else {
            format!("[{host}]:{port}")
        };
        let mut text = String::new();
        for path in DEFAULT_HOST_KEY_FILES {
            if let Ok(public) = fs::read_to_string(path) {
                text.push_str(&format!("{host} {}\n", public.trim()));
            }
        }
        if text.is_empty() {
            return Err(format!(
                "no host SSH public key found; install OpenSSH server and run the \
                 Arche SSH installer from projects/arche/deploy (looked in {})",
                DEFAULT_HOST_KEY_FILES.join(", ")
            ));
        }
        Ok(text)
    }

    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "generate encryption nonce".to_string())?;
        let key = aead_key(&self.master)?;
        let mut ciphertext = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| "encrypt agent SSH key".to_string())?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<String, String> {
        if sealed.len() <= NONCE_LEN {
            return Err("invalid encrypted agent SSH key".to_string());
        }
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let key = aead_key(&self.master)?;
        let mut plaintext = ciphertext.to_vec();
        let opened = key
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce)
                    .map_err(|_| "invalid encryption nonce".to_string())?,
                Aad::empty(),
                &mut plaintext,
            )
            .map_err(|_| "decrypt agent SSH key".to_string())?;
        String::from_utf8(opened.to_vec()).map_err(|_| "agent SSH key is not UTF-8".to_string())
    }
}

fn aead_key(master: &[u8; 32]) -> Result<LessSafeKey, String> {
    let key = UnboundKey::new(&AES_256_GCM, master)
        .map_err(|_| "invalid AES-GCM master key".to_string())?;
    Ok(LessSafeKey::new(key))
}

fn load_master_key(foundry_dir: &Path) -> Result<[u8; 32], String> {
    let path = foundry_dir.join("arche-key-master");
    if !path.exists() {
        // Preserve keys issued before the Arche rename.
        let legacy = foundry_dir.join("ds-key-master");
        if legacy.is_file() {
            let _ = fs::rename(&legacy, &path);
        }
    }
    if let Ok(bytes) = fs::read(&path) {
        return bytes
            .try_into()
            .map_err(|_| format!("{} must contain exactly 32 bytes", path.display()));
    }
    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "generate Arche key master".to_string())?;
    write_atomic(&path, &key)?;
    set_mode(&path, 0o600)?;
    Ok(key)
}

fn generate_keypair(account_id: Uuid) -> Result<(String, String), String> {
    let dir = std::env::temp_dir().join(format!("foundry-arche-key-{}", Uuid::now_v7()));
    ensure_private_dir(&dir)?;
    let key = dir.join("key");
    let result = (|| {
        run_ssh_keygen(&key, &format!("foundry-agent-{account_id}"))?;
        let public = fs::read_to_string(key.with_extension("pub"))
            .map_err(|error| format!("read generated public key: {error}"))?;
        let private = fs::read_to_string(&key)
            .map_err(|error| format!("read generated private key: {error}"))?;
        Ok((public, private))
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn fingerprint(public_key: &str) -> String {
    digest::digest(&digest::SHA256, public_key.trim().as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn run_ssh_keygen(path: &Path, comment: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let output = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(path)
        .output()
        .map_err(|error| format!("run ssh-keygen: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    set_mode(path, 0o600)?;
    set_mode(&path.with_extension("pub"), 0o644)?;
    Ok(())
}

/// The accounts whose Arche SSH key is the admin, from the host's list.
///
/// Nothing writes this file but the host (the control plane rewrites
/// `authorized_keys` from the database, which would erase a hand-added third argument):
/// it is the one place where "this key may move a protected branch" can be stated, and
/// because it is read on every rewrite, adding or removing a line takes effect at the next
/// regeneration without restarting anything.
fn read_admin_accounts(server_root: &Path) -> Result<HashSet<Uuid>, String> {
    let path = server_root.join(ADMINS_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        // No list means no admin key: the safe reading, and what a deployment that never
        // had one looks like.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let mut accounts = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let account = Uuid::parse_str(line).map_err(|error| {
            format!(
                "{}:{}: not an account id: {error}",
                path.display(),
                index + 1
            )
        })?;
        accounts.insert(account);
    }
    Ok(accounts)
}

/// Render the host `authorized_keys` file from the keys and allowlists on disk.
///
/// Blocking by nature - one `read_to_string` and one `stat` per account, then an atomic
/// rewrite - so its one caller runs it through `spawn_blocking`. It was inline in the async
/// write path, which meant every credential request did this file work on a runtime worker
/// while holding the credential lock.
fn render_authorized_keys(
    server_root: &Path,
    repos_root: &Path,
    keys: &[(Uuid, String)],
) -> Result<(), String> {
    // Who is the admin is a host decision and not an agent's: the list lives next to the keys
    // this file is rewritten from, so it survives every rewrite instead of being erased by the
    // next credential request.
    let admins = read_admin_accounts(server_root)?;
    let mut text = String::new();
    for (account_id, public_key) in keys {
        let allowlist = server_root.join("allowlists").join(account_id.to_string());
        let repo = fs::read_to_string(&allowlist).unwrap_or_default();
        let repo = repo.trim();
        if !repo.is_empty() && repos_root.join(repo).join(".arche").is_dir() {
            text.push_str(&authorized_keys_line(
                public_key,
                repos_root,
                repo,
                admins.contains(account_id),
            )?);
        }
    }
    let path = server_root.join("authorized_keys");
    write_atomic(&path, text.as_bytes())?;
    set_mode(&path, 0o644)
}

fn authorized_keys_line(
    public_key: &str,
    repos_root: &Path,
    repo: &str,
    admin: bool,
) -> Result<String, String> {
    // `foundry-arche-stdio <repos-root> <repo> [mode]`: the repository comes first because
    // the wrapper runs `arche serve --stdio --root <repos-root>/<repo>`, and `admin` is
    // the mode the same wrapper turns into `arche serve --stdio --admin`
    // (deploy/foundry-arche-stdio, docs/design.md §14.4).
    let mode = if admin { " admin" } else { "" };
    Ok(format!(
        "restrict,command=\"{} {} {}{}\" {}\n",
        FORCED_COMMAND,
        shell_arg(repos_root)?,
        shell_arg(Path::new(repo))?,
        mode,
        public_key.trim()
    ))
}

/// Quote a path for the forced command stored in `authorized_keys`.
///
/// sshd wraps the whole `command=` value in double quotes, so the path cannot
/// contain a double quote or backslash. Single quotes delimit shell arguments,
/// so they are rejected too rather than escaped.
fn shell_arg(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", path.display()))?;
    if text.is_empty()
        || text
            .bytes()
            .any(|byte| matches!(byte, b'\'' | b'"' | b'\\' | b'\n' | b'\r'))
    {
        return Err(format!(
            "path cannot be used in an SSH forced command: {}",
            path.display()
        ));
    }
    Ok(format!("'{text}'"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "missing parent".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temp = parent.join(format!(".{}.tmp", Uuid::now_v7()));
    {
        let mut file = fs::File::create(&temp)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync {}: {error}", temp.display()))?;
    }
    fs::rename(&temp, path).map_err(|error| format!("rename {}: {error}", path.display()))?;
    Ok(())
}

fn absolute_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|directory| directory.join(&path))
        .unwrap_or(path)
}

fn ensure_dir(path: &Path, mode: u32) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|error| format!("create {}: {error}", path.display()))?;
    set_mode(path, mode)
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    ensure_dir(path, 0o700)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| format!("chmod {}: {error}", path.display()))?;
    }
    let _ = mode;
    Ok(())
}

fn parse_base(base: &str) -> Result<(String, u16), String> {
    let rest = base
        .strip_prefix("ssh://")
        .ok_or_else(|| format!("arche_ssh_url must start with ssh://: {base}"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => (
            host.to_owned(),
            port.parse::<u16>()
                .map_err(|error| format!("invalid SSH port: {error}"))?,
        ),
        None => (host_port.to_owned(), 22),
    };
    if host.is_empty() {
        return Err("arche_ssh_url has an empty host".to_string());
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypts_and_decrypts_private_keys() {
        let master = [7u8; 32];
        let key = aead_key(&master).unwrap();
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let mut ciphertext = b"private key".to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::empty(),
            &mut ciphertext,
        )
        .unwrap();
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&ciphertext);
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let key = aead_key(&master).unwrap();
        let mut plaintext = ciphertext.to_vec();
        let opened = key
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce).unwrap(),
                Aad::empty(),
                &mut plaintext,
            )
            .unwrap();
        assert_eq!(opened, b"private key");
    }

    #[test]
    fn parses_ssh_base_with_a_custom_port() {
        assert_eq!(
            parse_base("ssh://foundry-arche@127.0.0.1:2222").unwrap(),
            ("127.0.0.1".to_string(), 2222)
        );
    }

    #[test]
    fn parses_ssh_base_with_the_default_port() {
        assert_eq!(
            parse_base("ssh://foundry-arche@127.0.0.1").unwrap(),
            ("127.0.0.1".to_string(), 22)
        );
    }

    #[test]
    fn builds_a_forced_command_with_the_host_paths() {
        let line = authorized_keys_line(
            "ssh-ed25519 AAAA agent\n",
            Path::new("/home/foundry/.foundry/arche"),
            "project-a",
            false,
        )
        .unwrap();
        assert_eq!(
            line,
            "restrict,command=\"/usr/local/bin/foundry-arche-stdio \
             '/home/foundry/.foundry/arche' 'project-a'\" \
             ssh-ed25519 AAAA agent\n"
        );
    }

    /// The admin mode of the wrapper is the third argument, in the order the wrapper
    /// parses (`<repos-root> <repo> [mode]`): a deployment that wrote the key line up
    /// differently would produce a key that cannot connect at all.
    #[test]
    fn an_admin_key_carries_the_wrapper_mode_argument() {
        let line = authorized_keys_line(
            "ssh-ed25519 AAAA agent\n",
            Path::new("/srv/arche"),
            "project-a",
            true,
        )
        .unwrap();
        assert_eq!(
            line,
            "restrict,command=\"/usr/local/bin/foundry-arche-stdio \
             '/srv/arche' 'project-a' admin\" \
             ssh-ed25519 AAAA agent\n"
        );
    }

    /// The host decides which keys are the admin, and the control plane has to read that
    /// decision back on every rewrite of `authorized_keys` - otherwise the third argument
    /// a deployment added by hand is gone at the next credential request.
    #[test]
    fn reads_the_hosts_admin_accounts() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().to_path_buf();
        let admin = Uuid::now_v7();
        let other = Uuid::now_v7();
        fs::write(
            root.join(ADMINS_FILE),
            format!("# the operator\n\n{admin}\n{other}\n"),
        )
        .unwrap();
        let accounts = read_admin_accounts(&root).unwrap();
        assert!(accounts.contains(&admin));
        assert!(accounts.contains(&other));

        // A line that is not an account id is an error: a key that silently stopped
        // being the admin would look configured and behave like a client.
        fs::write(root.join(ADMINS_FILE), "not-an-account\n").unwrap();
        let error = read_admin_accounts(&root).unwrap_err();
        assert!(error.contains("not an account id"), "{error}");

        // No list at all is "no admin keys", not a failure to rewrite the key file.
        fs::remove_file(root.join(ADMINS_FILE)).unwrap();
        assert!(read_admin_accounts(&root).unwrap().is_empty());
    }

    #[test]
    fn rejects_paths_that_cannot_be_quoted_for_ssh() {
        assert!(shell_arg(Path::new("/tmp/has space")).is_ok());
        assert!(shell_arg(Path::new("/tmp/has'quote")).is_err());
        assert!(shell_arg(Path::new("/tmp/has\"quote")).is_err());
        assert!(shell_arg(Path::new("")).is_err());
    }
}
