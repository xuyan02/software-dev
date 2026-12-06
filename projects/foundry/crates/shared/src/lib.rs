//! Cross-cutting configuration and telemetry shared by binaries.

use serde::Deserialize;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub const CONFIG_DIR: &str = ".foundry";
pub const DEFAULT_CONFIG_FILE: &str = "foundry.toml";
pub const DEFAULT_ADDR: &str = "127.0.0.1:8080";
pub const DEFAULT_SHELL_IMAGE: &str = "localhost/foundry-shell:1";

#[derive(Debug, Clone)]
pub struct Config {
    pub addr: SocketAddr,
    /// Postgres connection string. State is durable; the in-memory adapter is
    /// only used by tests.
    pub database_url: String,
    /// Root for runtime data: agent workspaces, logs, the Git gateway, run
    /// sockets and the SSH key material. It is the config file's directory
    /// unless `data_dir` says otherwise, so an existing `~/.foundry` keeps
    /// working unchanged.
    pub data_dir: PathBuf,
    /// Initial account used to authorize the first-run setup flow. This is an
    /// authorization identity, not an account; it is never stored.
    pub bootstrap_handle: String,
    /// Default display name prefilled on the new-administrator form.
    pub bootstrap_name: String,
    /// Initial password paired with `bootstrap_handle`. The pair gates the
    /// first-run setup flow: only someone who holds the configured values can
    /// create the first administrator. It is never the administrator's
    /// password and is required only while the account table is empty.
    pub bootstrap_password: Option<String>,
    pub session_ttl_hours: i64,
    /// Platform model API key used by managed agents. It is never written to
    /// the database; env `OPENAI_API_KEY` takes precedence over the file.
    pub openai_api_key: Option<String>,
    /// Optional platform model base URL and model name. Managed agent
    /// definitions are reconciled from these values at startup.
    pub openai_base_url: Option<String>,
    pub openai_model: Option<String>,
    /// Local Arche repository collection root; each project is one repository.
    pub arche_root: PathBuf,
    /// SSH base URL agents use to reach Arche repositories, for example
    /// `ssh://foundry-arche@10.0.0.5`. Defaults to the detected host IP and the
    /// host's sshd on port 22.
    pub arche_ssh_url: Option<String>,
    /// Built SPA assets for the workflow editor. The control plane serves
    /// `/workflows/editor/` from this directory and answers 503 while it is
    /// missing.
    pub editor_dir: PathBuf,
    /// GitHub App used to mint short-lived source repository tokens.
    pub github_app_id: Option<u64>,
    /// Path to the GitHub App private key. The key itself is never copied into
    /// the database or exposed to agents.
    pub github_app_private_key_file: Option<PathBuf>,
    /// GitHub API base; GitHub Enterprise uses `https://host/api/v3`.
    pub github_api_base: String,
    /// Container image used for an agent's persistent shell.
    pub shell_image: String,
    /// Desktop capsule image used by desktop final-artifact tests.
    pub desktop_image: String,
    /// Whether the browser cookies the console hands out carry `Secure`.
    ///
    /// The console cookie is the only identity this system gives a browser, so a copy of it
    /// taken off the wire is a 7-day login for the account that owned it. `HttpOnly` stops
    /// script from reading it and `SameSite=Lax` stops it riding a cross-site request; neither
    /// stops a plaintext request from carrying it.
    ///
    /// It is a setting rather than a constant because the shipped deployments are plain HTTP:
    /// the quick start listens on `127.0.0.1:8080` and `deploy/compose/docker-compose.yml`
    /// publishes `8080:8080` with no TLS, and a `Secure` cookie is not stored over `http` for a
    /// host other than loopback - the console would stop being able to log anyone in. A
    /// deployment that terminates TLS in front (or serves the console over TLS itself) sets
    /// this to true; the control plane warns at startup while it is false, because that is the
    /// only signal that session cookies are travelling in the clear.
    pub secure_cookies: bool,
    /// The file that was loaded, if any. `None` means defaults only.
    pub config_file: Option<PathBuf>,
    /// Whether `arche_root` is still the default derived from `data_dir`. An
    /// environment override of `FOUNDRY_DATA_DIR` moves it too; an explicit
    /// `arche_root` (file or environment) stays where it was configured.
    arche_root_from_data_dir: bool,
}

/// Flat TOML file. Every key is optional so the file can set only what it
/// needs; missing keys fall back to the built-in defaults.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    addr: Option<String>,
    database_url: Option<String>,
    /// Deprecated: projects are created explicitly after setup. Accepted so an
    /// older config file still starts, but ignored.
    #[serde(default)]
    project: Option<String>,
    /// Deprecated, see `project`.
    #[serde(default)]
    project_name: Option<String>,
    bootstrap_handle: Option<String>,
    bootstrap_name: Option<String>,
    bootstrap_password: Option<String>,
    session_ttl_hours: Option<i64>,
    openai_api_key: Option<String>,
    openai_base_url: Option<String>,
    openai_model: Option<String>,
    /// Root for runtime data: agent workspaces, logs, the Git gateway, run
    /// sockets and the SSH key material. Defaults to the directory holding this
    /// file (`~/.foundry`). `~/` is expanded; a relative path is resolved
    /// against that directory.
    data_dir: Option<String>,
    arche_root: Option<String>,
    arche_ssh_url: Option<String>,
    editor_dir: Option<String>,
    github_app_id: Option<GithubAppId>,
    github_app_private_key_file: Option<String>,
    github_api_base: Option<String>,
    shell_image: Option<String>,
    desktop_image: Option<String>,
    /// Send the console's cookies with `Secure`; see [`Config::secure_cookies`].
    secure_cookies: Option<bool>,
    /// Deprecated: human-review skipping is a project setting on the project
    /// page. Accepted and ignored so an older config file still starts.
    #[serde(default)]
    skip_human_review: Option<bool>,
}

/// TOML authors often quote the App ID even though GitHub shows a number.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum GithubAppId {
    Integer(u64),
    String(String),
}

impl GithubAppId {
    fn into_text(self) -> String {
        match self {
            Self::Integer(value) => value.to_string(),
            Self::String(value) => value,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid address: {0}")]
    InvalidAddr(String),
    #[error("invalid {name}: {value}")]
    InvalidNumber { name: &'static str, value: String },
    #[error(
        "database_url must be set in ~/.foundry/foundry.toml (for example postgres://foundry:foundry@localhost:5432/foundry)"
    )]
    MissingDatabaseUrl,
    #[error("failed to read config file {path}: {source}")]
    ReadConfig {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config file {path}: {source}")]
    ParseConfig {
        path: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid github_app_id: {0}")]
    InvalidGithubAppId(String),
    #[error("cannot read GitHub App private key {path}: {source}")]
    GithubPrivateKey {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

impl Config {
    /// Load configuration from `~/.foundry/foundry.toml`, then let environment
    /// variables override individual keys.
    ///
    /// The file is what a developer keeps on their machine; a container has no
    /// writable `~/.foundry` and no reason to carry one, so every key the file
    /// can set also has an environment variable (`FOUNDRY_*`, plus
    /// `DATABASE_URL` and `OPENAI_API_KEY`). Environment wins. The list is in
    /// `foundry.toml.example`; a key that is in neither place has no effect.
    pub fn from_file() -> Result<Self, ConfigError> {
        let path = default_config_path().filter(|path| path.is_file());
        let file = match &path {
            Some(path) => load_config_file(path)?,
            None => ConfigFile::default(),
        };
        if file.project.is_some() || file.project_name.is_some() {
            tracing::warn!(
                "config keys `project` and `project_name` are obsolete and ignored; \
                 projects are created explicitly after first-run setup"
            );
        }
        // `DATABASE_URL` is the one key the file cannot be expected to carry in
        // a container: resolve it first so a deployment that only sets the
        // environment does not fail with `MissingDatabaseUrl`.
        let mut config =
            Self::resolve_with_database_url(file, path, std::env::var("DATABASE_URL").ok())?;
        config.apply_env(|name| std::env::var(name).ok())?;
        Ok(config)
    }

    /// Overlay the environment on the values already resolved from the file.
    ///
    /// `lookup` is the environment (`std::env::var` in production) so the rules
    /// below can be exercised without touching the process environment.
    fn apply_env(&mut self, lookup: impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let text = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        // The three bootstrap values are used **verbatim**, like their file counterparts
        // (`bootstrap_password` below is compared as written, and the handle/name are stored
        // as written). Trimming only the environment side meant the same passphrase produced
        // two different strings depending on where it came from: a `docker secret` file with a
        // trailing newline, or a passphrase that starts with a space, was silently shortened
        // in the container and `/setup` then answered "wrong password" for the value the
        // operator had. An empty value is still "not set".
        let verbatim = |name: &str| lookup(name).filter(|value| !value.is_empty());
        if let Some(value) = text("FOUNDRY_ADDR") {
            self.addr = value
                .parse()
                .map_err(|_| ConfigError::InvalidAddr(value.clone()))?;
        }
        if let Some(value) = text("DATABASE_URL") {
            self.database_url = value;
        }
        if let Some(value) = verbatim("FOUNDRY_BOOTSTRAP_HANDLE") {
            self.bootstrap_handle = value;
        }
        if let Some(value) = verbatim("FOUNDRY_BOOTSTRAP_NAME") {
            self.bootstrap_name = value;
        }
        if let Some(value) = verbatim("FOUNDRY_BOOTSTRAP_PASSWORD") {
            self.bootstrap_password = Some(value);
        }
        if let Some(value) = text("FOUNDRY_SESSION_TTL_HOURS") {
            let hours = value
                .parse::<i64>()
                .map_err(|_| ConfigError::InvalidNumber {
                    name: "session_ttl_hours",
                    value: value.clone(),
                })?;
            self.session_ttl_hours = checked_session_ttl(hours, &value)?;
        }
        if let Some(value) = text("FOUNDRY_EDITOR_DIR") {
            self.editor_dir = PathBuf::from(value);
        }
        if let Some(value) = text("OPENAI_API_KEY") {
            self.openai_api_key = Some(value);
        }
        if let Some(value) = text("FOUNDRY_OPENAI_BASE_URL") {
            self.openai_base_url = Some(value);
        }
        if let Some(value) = text("FOUNDRY_OPENAI_MODEL") {
            self.openai_model = Some(value);
        }
        if let Some(value) = text("FOUNDRY_DATA_DIR") {
            let base = self
                .config_file
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(CONFIG_DIR));
            self.data_dir = resolve_data_dir(&value, &base);
            if self.arche_root_from_data_dir {
                self.arche_root = self.data_dir.join("arche");
            }
        }
        if let Some(value) = text("FOUNDRY_ARCHE_ROOT") {
            self.arche_root = PathBuf::from(value);
            self.arche_root_from_data_dir = false;
        }
        if let Some(value) = text("FOUNDRY_ARCHE_SSH_URL") {
            self.arche_ssh_url = Some(value);
        }
        if let Some(value) = text("FOUNDRY_SHELL_IMAGE") {
            self.shell_image = value;
        }
        if let Some(value) = text("FOUNDRY_DESKTOP_IMAGE") {
            self.desktop_image = value;
        }
        if let Some(value) = text("FOUNDRY_SECURE_COOKIES") {
            self.secure_cookies = parse_bool("secure_cookies", &value)?;
        }
        // The GitHub App credentials have the same environment form as every other
        // key: a container carries no `~/.foundry/foundry.toml`, so without these
        // `GitHubApp::from_config` always answered `None` and the short-lived
        // repository tokens were unavailable in every deployment.
        if let Some(value) = text("FOUNDRY_GITHUB_APP_ID") {
            self.github_app_id = Some(
                value
                    .parse::<u64>()
                    .map_err(|_| ConfigError::InvalidGithubAppId(value.clone()))?,
            );
        }
        if let Some(value) = text("FOUNDRY_GITHUB_APP_PRIVATE_KEY_FILE") {
            let path = PathBuf::from(value);
            // Same check the file path goes through: a path that cannot be read is
            // reported at load time, not when the first token is requested.
            std::fs::read(&path).map_err(|source| ConfigError::GithubPrivateKey {
                path: path.display().to_string(),
                source,
            })?;
            self.github_app_private_key_file = Some(path);
        }
        if let Some(value) = text("FOUNDRY_GITHUB_API_BASE") {
            self.github_api_base = value.trim_end_matches('/').to_string();
        }
        Ok(())
    }

    /// Resolve a configuration file that carries its own database URL.
    #[cfg(test)]
    fn resolve(file: ConfigFile, config_file: Option<PathBuf>) -> Result<Self, ConfigError> {
        Self::resolve_with_database_url(file, config_file, None)
    }

    fn resolve_with_database_url(
        file: ConfigFile,
        config_file: Option<PathBuf>,
        fallback_database_url: Option<String>,
    ) -> Result<Self, ConfigError> {
        let addr_text = file.addr.unwrap_or_else(|| DEFAULT_ADDR.to_string());
        let addr = addr_text
            .trim()
            .parse()
            .map_err(|_| ConfigError::InvalidAddr(addr_text))?;
        let session_ttl_hours = checked_session_ttl(file.session_ttl_hours.unwrap_or(168), "168")?;
        let database_url = file
            .database_url
            .or(fallback_database_url)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or(ConfigError::MissingDatabaseUrl)?;
        let github_app_id = file
            .github_app_id
            .map(GithubAppId::into_text)
            .map(|value| {
                value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| ConfigError::InvalidGithubAppId(value))
            })
            .transpose()?;
        let github_app_private_key_file = file
            .github_app_private_key_file
            .map(|value| PathBuf::from(value.trim()))
            .filter(|path| !path.as_os_str().is_empty());
        if let Some(path) = &github_app_private_key_file {
            std::fs::read(path).map_err(|source| ConfigError::GithubPrivateKey {
                path: path.display().to_string(),
                source,
            })?;
        }
        let github_api_base = file
            .github_api_base
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "https://api.github.com".to_string());
        let shell_image = file
            .shell_image
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_SHELL_IMAGE.to_string());
        let desktop_image = file
            .desktop_image
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "localhost/linux-capsule:1".to_string());
        let foundry_dir = default_config_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(".foundry"));
        let data_dir = file
            .data_dir
            .map(|value| resolve_data_dir(&value, &foundry_dir))
            .unwrap_or_else(|| foundry_dir.clone());
        let configured_arche_root = file
            .arche_root
            .map(|value| PathBuf::from(value.trim()))
            .filter(|path| !path.as_os_str().is_empty());
        let arche_root_from_data_dir = configured_arche_root.is_none();
        let arche_root = configured_arche_root.unwrap_or_else(|| data_dir.join("arche"));
        let arche_ssh_url = file
            .arche_ssh_url
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty());
        let _ = file.skip_human_review;
        Ok(Self {
            addr,
            database_url,
            data_dir,
            bootstrap_handle: file.bootstrap_handle.unwrap_or_else(|| "admin".to_string()),
            bootstrap_name: file
                .bootstrap_name
                .unwrap_or_else(|| "Administrator".to_string()),
            // The initial password is compared verbatim, so do not trim it:
            // leading and trailing spaces are part of the secret if the
            // operator put them there.
            bootstrap_password: file.bootstrap_password.filter(|value| !value.is_empty()),
            session_ttl_hours,
            openai_api_key: file.openai_api_key.filter(|value| !value.is_empty()),
            openai_base_url: file.openai_base_url.filter(|value| !value.is_empty()),
            openai_model: file.openai_model.filter(|value| !value.is_empty()),
            arche_ssh_url,
            arche_root,
            editor_dir: PathBuf::from(
                file.editor_dir
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "web/workflow-editor/dist".to_string()),
            ),
            github_app_id,
            github_app_private_key_file,
            github_api_base,
            shell_image,
            desktop_image,
            secure_cookies: file.secure_cookies.unwrap_or(false),
            config_file,
            arche_root_from_data_dir,
        })
    }
}

/// The user config file path: `~/.foundry/foundry.toml`. Returns `None` when
/// `HOME` is not set.
pub fn default_config_path() -> Option<PathBuf> {
    config_home(std::env::var_os("HOME")).map(|dir| dir.join(CONFIG_DIR).join(DEFAULT_CONFIG_FILE))
}

/// A session TTL the login path can add to "now" without leaving the range
/// `time` can represent; `AuthService` adds it to `OffsetDateTime::now_utc()`
/// and panics on an out-of-range result, which would make every login fail.
/// Parse a configuration flag. Accepts the spellings TOML, shells and container
/// environments actually use instead of leaving `1`/`yes` to fail at a later layer.
fn parse_bool(name: &'static str, value: &str) -> Result<bool, ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::InvalidNumber {
            name,
            value: value.to_string(),
        }),
    }
}

fn checked_session_ttl(hours: i64, value: &str) -> Result<i64, ConfigError> {
    const MAX_TTL_HOURS: i64 = 87600; // ten years
    if (1..=MAX_TTL_HOURS).contains(&hours) {
        Ok(hours)
    } else {
        Err(ConfigError::InvalidNumber {
            name: "session_ttl_hours",
            value: value.to_string(),
        })
    }
}

fn config_home(home: Option<OsString>) -> Option<PathBuf> {
    home.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn home_dir() -> Option<PathBuf> {
    config_home(std::env::var_os("HOME"))
}

/// Expand `~/` against HOME and resolve a relative path against `base`.
fn resolve_data_dir(value: &str, base: &Path) -> PathBuf {
    let value = value.trim();
    if value.is_empty() {
        return base.to_path_buf();
    }
    if value == "~" {
        return home_dir().unwrap_or_else(|| base.to_path_buf());
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| base.join(rest));
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// The per-user Foundry data directory: `~/.foundry`, falling back to
/// `.foundry`.
///
/// This is where the config file lives. Runtime data goes to [`data_dir`].
pub fn default_foundry_dir() -> PathBuf {
    default_config_path()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from(CONFIG_DIR))
}

/// The directory holding runtime data: `FOUNDRY_DATA_DIR`, then the
/// `data_dir` key in `~/.foundry/foundry.toml`, then `~/.foundry` itself.
///
/// The control plane reads this from its [`Config`]; agentd and the console's
/// source cache do not load the full config, so they resolve the same key
/// here. A relative `data_dir` is resolved against the config file's
/// directory, and `~/` is expanded.
pub fn data_dir() -> PathBuf {
    let base = default_foundry_dir();
    if let Ok(value) = std::env::var("FOUNDRY_DATA_DIR") {
        let value = value.trim();
        if !value.is_empty() {
            return resolve_data_dir(value, &base);
        }
    }
    if let Some(path) = default_config_path()
        && let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(file) = toml::from_str::<DataDirConfig>(&text)
        && let Some(value) = file.data_dir
    {
        return resolve_data_dir(&value, &base);
    }
    base
}

/// Only the key [`data_dir`] needs, so an unrelated config error does not
/// change where agentd writes.
#[derive(Debug, Default, Deserialize)]
struct DataDirConfig {
    data_dir: Option<String>,
}

/// The persistent host directory mounted at `/home` in one agent's shell.
pub fn default_agent_workspace_dir(agent_id: &str) -> PathBuf {
    data_dir().join("workspaces").join(agent_id)
}

/// Create a directory readable and writable only by the current user.
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn load_config_file(path: &Path) -> Result<ConfigFile, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::ReadConfig {
        path: path.display().to_string(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| ConfigError::ParseConfig {
        path: path.display().to_string(),
        source,
    })
}

/// Plain-text log streams for managed agents.
///
/// The control plane captures each `foundry-agentd` process's stdout/stderr
/// into a process log; an agent's file is linked to that stream while the
/// agent is hosted there. The console tails these files. There is no
/// structured record layer: the existing `tracing` output is the log.
#[derive(Debug, Clone)]
pub struct AgentLogFiles {
    dir: PathBuf,
}

impl AgentLogFiles {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<data_dir>/logs/agents`; `data_dir` defaults to `~/.foundry`.
    pub fn default_dir() -> PathBuf {
        data_dir().join("logs").join("agents")
    }

    pub fn path(&self, agent_id: &str) -> PathBuf {
        self.dir.join(format!("{agent_id}.log"))
    }

    /// The file `rotate_if_larger` moved the previous process's output to.
    pub fn rotated_path(&self, agent_id: &str) -> PathBuf {
        self.path(agent_id).with_extension("log.1")
    }

    pub fn ensure_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)
    }

    /// Cheap change detector for the log viewer: size and mtime.
    ///
    /// The rotated file is part of what the viewer shows (`tail` reads it), so a rotation has
    /// to move the fingerprint: without it the page kept the previous body and only the new
    /// process's first lines ever appeared.
    pub fn fingerprint(&self, agent_id: &str) -> std::io::Result<String> {
        let current = describe(&self.path(agent_id))?;
        let rotated = describe(&self.rotated_path(agent_id))?;
        Ok(format!("{current}|{rotated}"))
    }

    /// Read at most `max_bytes` from the end of the log. A partial first line
    /// is dropped so the viewer starts on a line boundary.
    ///
    /// `rotate_if_larger` keeps the previous process's output as `<id>.log.1`, and that file is
    /// where the reason a process stopped is written - a crash and its restart is exactly when
    /// the viewer is opened. Reading only `<id>.log` showed the few lines the new process had
    /// written so far, and the next rotation renamed over the file that nobody had read. The
    /// newest `max_bytes` are taken across both files, so what the page shows is one continuous
    /// history rather than one process's lifetime.
    pub fn tail(&self, agent_id: &str, max_bytes: u64) -> std::io::Result<String> {
        let (current, current_cut) = read_to_end(&self.path(agent_id), max_bytes)?;
        let mut buffer = current;
        let mut cut = current_cut;
        if (buffer.len() as u64) < max_bytes {
            let (older, older_cut) = read_to_end(
                &self.rotated_path(agent_id),
                max_bytes - buffer.len() as u64,
            )?;
            if !older.is_empty() {
                let mut combined = older;
                combined.extend_from_slice(&buffer);
                buffer = combined;
                cut = older_cut;
            }
        }
        if cut && let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
            buffer.drain(..=index);
        }
        Ok(String::from_utf8_lossy(&buffer).into_owned())
    }

    /// Start each process with a bounded file. The previous file is kept as
    /// `<id>.log.1`, replacing any older rotation.
    pub fn rotate_if_larger(&self, agent_id: &str, max_bytes: u64) -> std::io::Result<()> {
        let path = self.path(agent_id);
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.len() > max_bytes => {
                std::fs::rename(&path, path.with_extension("log.1"))?;
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// `len:mtime` of one log file, `none` when it is not there.
fn describe(path: &Path) -> std::io::Result<String> {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let modified = metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            Ok(format!("{}:{}", metadata.len(), modified.as_nanos()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("none".to_string()),
        Err(error) => Err(error),
    }
}

/// At most `max_bytes` from the end of one file, and whether the start was cut.
fn read_to_end(path: &Path, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), false));
        }
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buffer = Vec::new();
    file.take(max_bytes).read_to_end(&mut buffer)?;
    Ok((buffer, start > 0))
}

/// Initialize tracing once. Safe to call from tests.
pub fn init_tracing(default_filter: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_ansi(std::io::stdout().is_terminal())
        .try_init();
}

/// Initialize tracing for agent processes captured into the console log.
/// The agent log viewer only shows message content, so omit timestamp, level,
/// target and source location.
pub fn init_agent_tracing(default_filter: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .without_time()
        .with_level(false)
        .with_target(false)
        .with_file(false)
        .with_line_number(false)
        .with_ansi(false)
        .try_init();
}

/// Agentd tracing that also writes each agent's events to its own log file.
///
/// One agentd process hosts every agent, so its stdout is one interleaved
/// stream. The console shows one log per agent, and this layer copies the
/// events emitted inside an `agent_id` span to `<agent-id>.log`.
pub fn init_agent_tracing_with_agent_files(default_filter: &str, directory: impl Into<PathBuf>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .without_time()
                .with_level(false)
                .with_target(false)
                .with_file(false)
                .with_line_number(false)
                .with_ansi(false),
        )
        .with(AgentFileLayer::new(directory.into()));
    let _ = registry.try_init();
}

/// Per-agent log files are rotated at this size; the console reads
/// `<id>.log` and `<id>.log.1` as one history.
const AGENT_LOG_ROTATE_BYTES: u64 = 16 * 1024 * 1024;

/// The agent id carried by a worker's span.
struct AgentSpan(String);

struct AgentFileLayer {
    directory: PathBuf,
    files: std::sync::Mutex<std::collections::HashMap<String, std::fs::File>>,
}

impl AgentFileLayer {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            files: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn write(&self, agent_id: &str, line: &str) {
        use std::io::Write as _;

        let mut files = match self.files.lock() {
            Ok(files) => files,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !files.contains_key(agent_id) {
            match open_agent_log(&self.directory, agent_id) {
                Some(file) => {
                    files.insert(agent_id.to_string(), file);
                }
                None => return,
            }
        }
        if let Some(file) = files.get_mut(agent_id) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

fn open_agent_log(directory: &Path, agent_id: &str) -> Option<std::fs::File> {
    let _ = std::fs::create_dir_all(directory);
    let path = directory.join(format!("{agent_id}.log"));
    // The control plane used to point this path at the shared agentd log.
    // Replace that link instead of appending into it.
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && metadata.file_type().is_symlink()
    {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(metadata) = std::fs::metadata(&path)
        && metadata.len() > AGENT_LOG_ROTATE_BYTES
    {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()
}

impl<S> tracing_subscriber::layer::Layer<S> for AgentFileLayer
where
    S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
{
    fn on_new_span(
        &self,
        attributes: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        use tracing::field::{Field, Visit};

        struct AgentId(Option<String>);

        impl Visit for AgentId {
            fn record_str(&mut self, field: &Field, value: &str) {
                if field.name() == "agent_id" {
                    self.0 = Some(value.to_string());
                }
            }

            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "agent_id" && self.0.is_none() {
                    self.0 = Some(format!("{value:?}"));
                }
            }
        }

        let mut visitor = AgentId(None);
        attributes.record(&mut visitor);
        if let Some(agent_id) = visitor.0
            && let Some(span) = context.span(id)
        {
            span.extensions_mut().insert(AgentSpan(agent_id));
        }
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        use tracing::field::{Field, Visit};

        let Some(scope) = context.event_scope(event) else {
            return;
        };
        let mut agent_id = None;
        for span in scope.from_root() {
            if let Some(value) = span.extensions().get::<AgentSpan>() {
                agent_id = Some(value.0.clone());
            }
        }
        let Some(agent_id) = agent_id else {
            return;
        };

        #[derive(Default)]
        struct Line {
            message: String,
            fields: String,
        }

        impl Visit for Line {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    let _ =
                        std::fmt::Write::write_fmt(&mut self.message, format_args!("{value:?}"));
                } else {
                    if !self.fields.is_empty() {
                        self.fields.push(' ');
                    }
                    let _ = std::fmt::Write::write_fmt(
                        &mut self.fields,
                        format_args!("{}={value:?}", field.name()),
                    );
                }
            }
        }

        let mut line = Line::default();
        event.record(&mut line);
        let mut text = line.message;
        if !line.fields.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&line.fields);
        }
        text.push('\n');
        self.write(&agent_id, &text);
    }
}

/// Remove the tracing prefix from captured agent log lines.
///
/// Old log files still contain `timestamp LEVEL target: message`; the viewer
/// strips it so it can show only message content.
pub fn strip_agent_log_prefixes(log: &str) -> String {
    log.lines()
        .map(strip_agent_log_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_agent_log_line(line: &str) -> &str {
    let trimmed = line.trim_start();
    let Some(space) = trimmed.find(|character: char| character.is_whitespace()) else {
        return line;
    };
    let timestamp = &trimmed[..space];
    if !looks_like_timestamp(timestamp) {
        return line;
    }
    let rest = trimmed[space..].trim_start();
    let mut level_rest = None;
    for level in ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"] {
        if let Some(value) = rest.strip_prefix(level) {
            level_rest = Some(value);
            break;
        }
    }
    let Some(rest) = level_rest else {
        return line;
    };
    let rest = rest.trim_start();
    let message = rest
        .split_once(": ")
        .map(|(_, message)| message)
        .unwrap_or(rest);
    strip_shell_output_prefix(message)
}

fn strip_shell_output_prefix(message: &str) -> &str {
    let Some(rest) = message.strip_prefix("shell output stream=\"") else {
        return message;
    };
    let Some(index) = rest.find("\" line=") else {
        return message;
    };
    &rest[index + "\" line=".len()..]
}

fn looks_like_timestamp(value: &str) -> bool {
    value.len() >= 20
        && value.starts_with(|character: char| character.is_ascii_digit())
        && value.contains('T')
        && value.ends_with('Z')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> ConfigFile {
        toml::from_str(text).expect("valid config file")
    }

    fn resolve(config: ConfigFile) -> Result<Config, ConfigError> {
        Config::resolve(config, None)
    }

    /// Resolve the file, then overlay `env` exactly as `from_file` overlays the
    /// process environment.
    fn resolve_with_env(config: ConfigFile, env: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        };
        let mut config = Config::resolve_with_database_url(config, None, lookup("DATABASE_URL"))?;
        config.apply_env(lookup)?;
        Ok(config)
    }

    #[test]
    fn environment_overrides_the_file_and_leaves_other_keys_alone() {
        // The deployment shape: no config file in the image, everything from
        // the environment (deploy/docker/Dockerfile, deploy/compose).
        let config = resolve_with_env(
            ConfigFile::default(),
            &[
                ("FOUNDRY_ADDR", "0.0.0.0:8080"),
                ("DATABASE_URL", "postgres://foundry@postgres/foundry"),
                ("FOUNDRY_BOOTSTRAP_PASSWORD", "setup-pass"),
                ("FOUNDRY_EDITOR_DIR", "/usr/local/share/foundry-editor"),
                ("FOUNDRY_SHELL_IMAGE", "ghcr.io/acme/shell:1"),
            ],
        )
        .unwrap();
        assert_eq!(config.addr.to_string(), "0.0.0.0:8080");
        assert_eq!(config.database_url, "postgres://foundry@postgres/foundry");
        assert_eq!(config.bootstrap_password.as_deref(), Some("setup-pass"));
        assert_eq!(
            config.editor_dir,
            PathBuf::from("/usr/local/share/foundry-editor")
        );
        assert_eq!(config.shell_image, "ghcr.io/acme/shell:1");
        // Keys nobody set keep the file/default values.
        assert_eq!(config.session_ttl_hours, 168);
        assert_eq!(config.desktop_image, "localhost/linux-capsule:1");
    }

    #[test]
    fn data_dir_relocates_the_arche_default() {
        let config = resolve(file(
            r#"
database_url = "postgres://foundry@localhost/foundry"
data_dir = "/srv/foundry-data"
"#,
        ))
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/srv/foundry-data"));
        assert_eq!(config.arche_root, PathBuf::from("/srv/foundry-data/arche"));
    }

    #[test]
    fn an_explicit_arche_root_does_not_follow_data_dir() {
        let config = resolve(file(
            r#"
database_url = "postgres://foundry@localhost/foundry"
data_dir = "/srv/foundry-data"
arche_root = "/srv/arche"
"#,
        ))
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/srv/foundry-data"));
        assert_eq!(config.arche_root, PathBuf::from("/srv/arche"));
    }

    #[test]
    fn the_environment_data_dir_moves_the_arche_default_too() {
        let config = resolve_with_env(
            file(r#"database_url = "postgres://foundry@localhost/foundry""#),
            &[("FOUNDRY_DATA_DIR", "/mnt/foundry-data")],
        )
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/mnt/foundry-data"));
        assert_eq!(config.arche_root, PathBuf::from("/mnt/foundry-data/arche"));
    }

    #[test]
    fn an_explicit_arche_root_stays_when_the_environment_moves_data_dir() {
        let config = resolve_with_env(
            file(
                r#"
database_url = "postgres://foundry@localhost/foundry"
arche_root = "/srv/arche"
"#,
            ),
            &[("FOUNDRY_DATA_DIR", "/mnt/foundry-data")],
        )
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/mnt/foundry-data"));
        assert_eq!(config.arche_root, PathBuf::from("/srv/arche"));
    }

    /// A key the file can set must also be settable from the environment: a
    /// container has no `~/.foundry/foundry.toml`, so a key with no variable is a
    /// capability the deployment cannot switch on at all.
    #[test]
    fn every_file_key_has_an_environment_variable() {
        let dir = std::env::temp_dir().join(format!(
            "foundry-config-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("github-app.pem");
        std::fs::write(&key, "-----BEGIN RSA PRIVATE KEY-----").unwrap();
        let key_text = key.display().to_string();

        let config = resolve_with_env(
            ConfigFile::default(),
            &[
                ("DATABASE_URL", "postgres://foundry@postgres/foundry"),
                ("FOUNDRY_GITHUB_APP_ID", "123456"),
                ("FOUNDRY_GITHUB_APP_PRIVATE_KEY_FILE", &key_text),
                ("FOUNDRY_GITHUB_API_BASE", "https://git.example.com/api/v3/"),
            ],
        )
        .unwrap();
        assert_eq!(config.github_app_id, Some(123456));
        assert_eq!(
            config.github_app_private_key_file.as_deref(),
            Some(key.as_path())
        );
        assert_eq!(config.github_api_base, "https://git.example.com/api/v3");

        // A key file that cannot be read is refused at load time, like the file
        // form of the same key.
        let error = resolve_with_env(
            ConfigFile::default(),
            &[
                ("DATABASE_URL", "postgres://foundry@postgres/foundry"),
                (
                    "FOUNDRY_GITHUB_APP_PRIVATE_KEY_FILE",
                    "/definitely/missing/github-app.pem",
                ),
            ],
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::GithubPrivateKey { .. }));

        let error = resolve_with_env(
            ConfigFile::default(),
            &[
                ("DATABASE_URL", "postgres://foundry@postgres/foundry"),
                ("FOUNDRY_GITHUB_APP_ID", "not-a-number"),
            ],
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::InvalidGithubAppId(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn environment_wins_over_the_file() {
        let config = resolve_with_env(
            file(
                r#"
                    addr = "127.0.0.1:9000"
                    database_url = "postgres://foundry@db/foundry"
                    "#,
            ),
            &[
                ("FOUNDRY_ADDR", "0.0.0.0:8081"),
                ("DATABASE_URL", "postgres://foundry@other/foundry"),
            ],
        )
        .unwrap();
        assert_eq!(config.addr.to_string(), "0.0.0.0:8081");
        assert_eq!(config.database_url, "postgres://foundry@other/foundry");
    }

    #[test]
    fn a_session_ttl_the_login_path_cannot_add_is_refused() {
        // `Session::new` adds the ttl to `now`; a zero ttl was silently clamped
        // to one hour and an enormous one panicked on every login.
        for value in ["0", "-5", "100000000"] {
            let error = resolve_with_env(
                ConfigFile::default(),
                &[
                    ("DATABASE_URL", "postgres://foundry@db/foundry"),
                    ("FOUNDRY_SESSION_TTL_HOURS", value),
                ],
            )
            .unwrap_err();
            assert!(
                matches!(
                    error,
                    ConfigError::InvalidNumber {
                        name: "session_ttl_hours",
                        ..
                    }
                ),
                "{value} should be refused, got {error:?}"
            );
        }
        let error = resolve(file(
            r#"
                database_url = "postgres://foundry@db/foundry"
                session_ttl_hours = 0
                "#,
        ))
        .unwrap_err();
        assert!(matches!(error, ConfigError::InvalidNumber { .. }));
    }

    #[test]
    fn an_empty_editor_dir_falls_back_to_the_default() {
        let config = resolve(file(
            r#"
                database_url = "postgres://foundry@db/foundry"
                editor_dir = "  "
                "#,
        ))
        .unwrap();
        assert_eq!(config.editor_dir, PathBuf::from("web/workflow-editor/dist"));
    }

    #[test]
    fn file_values_are_used_and_defaults_fill_the_rest() {
        let config = resolve(file(
            r#"
                addr = "0.0.0.0:9000"
                database_url = "postgres://foundry@db/foundry"
                session_ttl_hours = 24
                bootstrap_password = "file-setup-pass"
                "#,
        ))
        .unwrap();
        assert_eq!(config.addr.to_string(), "0.0.0.0:9000");
        assert_eq!(config.database_url, "postgres://foundry@db/foundry");
        assert_eq!(config.session_ttl_hours, 24);
        assert_eq!(config.editor_dir, PathBuf::from("web/workflow-editor/dist"));
        assert_eq!(config.bootstrap_handle, "admin");
        assert_eq!(
            config.bootstrap_password.as_deref(),
            Some("file-setup-pass")
        );
        assert!(config.config_file.is_none());
    }

    #[test]
    fn shell_image_has_a_default_and_can_be_overridden() {
        let config = resolve(file("database_url = \"postgres://foundry@db/foundry\"")).unwrap();
        assert_eq!(config.shell_image, DEFAULT_SHELL_IMAGE);

        let config = resolve(
            file(
                "database_url = \"postgres://foundry@db/foundry\"\nshell_image = \"ghcr.io/acme/shell:1\"",
            ),
        )
        .unwrap();
        assert_eq!(config.shell_image, "ghcr.io/acme/shell:1");
    }

    #[test]
    fn github_app_settings_are_loaded_and_the_key_path_is_checked() {
        let key = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let config = resolve(file(&format!(
            r#"
                database_url = "postgres://foundry@db/foundry"
                github_app_id = 123456
                github_app_private_key_file = "{}"
                github_api_base = "https://git.example.com/api/v3/"
                "#,
            key.display()
        )))
        .unwrap();
        assert_eq!(config.github_app_id, Some(123456));
        assert_eq!(
            config.github_app_private_key_file.as_deref(),
            Some(key.as_path())
        );
        assert_eq!(config.github_api_base, "https://git.example.com/api/v3");
    }

    #[test]
    fn missing_github_app_private_key_is_rejected() {
        let error = resolve(file(
            r#"
                database_url = "postgres://foundry@db/foundry"
                github_app_private_key_file = "/definitely/missing/github-app.pem"
                "#,
        ))
        .unwrap_err();
        assert!(matches!(error, ConfigError::GithubPrivateKey { .. }));
    }

    #[test]
    fn model_settings_come_from_the_file() {
        let config = resolve(file(
            r#"
                database_url = "postgres://foundry@db/foundry"
                openai_api_key = "file-key"
                openai_base_url = "https://api.deepseek.com/v1"
                openai_model = "deepseek-chat"
                "#,
        ))
        .unwrap();
        assert_eq!(config.openai_api_key.as_deref(), Some("file-key"));
        assert_eq!(
            config.openai_base_url.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(config.openai_model.as_deref(), Some("deepseek-chat"));
    }

    #[test]
    fn database_url_is_required() {
        assert!(matches!(
            resolve(ConfigFile::default()),
            Err(ConfigError::MissingDatabaseUrl)
        ));
        assert!(matches!(
            resolve(file("database_url = \"\"")),
            Err(ConfigError::MissingDatabaseUrl)
        ));
    }

    #[test]
    fn obsolete_project_seed_keys_are_accepted_but_ignored() {
        let config = resolve(file(
            r#"
                database_url = "postgres://foundry@db/foundry"
                project = "default"
                project_name = "Default"
                "#,
        ))
        .unwrap();
        assert_eq!(config.database_url, "postgres://foundry@db/foundry");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<ConfigFile>("unknown = 1").is_err());
    }

    #[test]
    fn config_home_uses_home() {
        assert_eq!(
            config_home(Some(OsString::from("/home/tester"))),
            Some(PathBuf::from("/home/tester"))
        );
        assert_eq!(config_home(Some(OsString::new())), None);
        assert_eq!(config_home(None), None);
    }

    #[test]
    fn strips_agent_log_prefixes() {
        let log = "2026-11-16T16:31:01.059632Z  INFO foundry_agentd: dispatcher sweep started\n\
2026-11-16T16:31:01.583506Z  INFO foundry_agent_runtime::tools: count=0\n\
2026-11-16T16:31:01.600000Z  INFO foundry_agentd::shell: shell output stream=\"stdout\" line=contents\n\
plain output\n";
        assert_eq!(
            strip_agent_log_prefixes(log),
            "dispatcher sweep started\ncount=0\ncontents\nplain output"
        );
    }

    #[test]
    fn agent_log_files_tail_and_truncate() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "foundry-agent-logs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let logs = AgentLogFiles::new(dir.clone());
        logs.ensure_dir().unwrap();
        let path = logs.path("agent");
        std::fs::write(&path, "line one\nline two\nline three\n").unwrap();

        assert_eq!(logs.tail("agent", 12).unwrap(), "line three\n");
        logs.rotate_if_larger("agent", 5).unwrap();
        assert!(!path.exists());
        assert!(path.with_extension("log.1").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn routes_events_inside_an_agent_span_to_that_agents_log() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "foundry-agent-routing-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        init_agent_tracing_with_agent_files("info", dir.clone());

        let agent = "01a24583-1c37-716d-a489-0f4b96f97243";
        {
            let span = tracing::info_span!("agent", agent_id = %agent);
            let _entered = span.enter();
            tracing::info!(task_id = "t1", "agent task started");
        }
        tracing::info!("shared line");

        let text = std::fs::read_to_string(dir.join(format!("{agent}.log"))).unwrap();
        assert!(text.contains("agent task started"), "{text}");
        assert!(text.contains("task_id=\"t1\""), "{text}");
        assert!(!text.contains("shared line"), "{text}");

        std::fs::remove_dir_all(&dir).ok();
    }
}
