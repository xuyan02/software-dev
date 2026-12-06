//! A small, opinionated library for running a Linux application inside an
//! isolated, rootless Podman capsule.
//!
//! Desktop mode supplies Xvfb, a lightweight window manager and the
//! screenshot/input sidecar. Headless mode skips X entirely. Both modes expose
//! only the minimal surface: create, screenshot/input, exec, upload/download and
//! stop.
//!
//! It is not a hard security boundary: containers share the host kernel. Use a
//! microVM if the workload is adversarial.

mod podman;
mod sidecar_client;

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Default base image built by `install.sh`.
const DEFAULT_IMAGE: &str = "localhost/linux-capsule:1";
/// Default Podman network created by `install.sh`.
const DEFAULT_NETWORK: &str = "linux-capsule";
/// How many hex characters of a UUID a container name keeps. 12 hex digits (48 bits) keeps
/// concurrent capsules on one host apart and stays readable in `podman ps`.
const ID_LEN: usize = 12;
/// How many times a desktop capsule tries the port probe + `podman start` pair when the
/// host port it picked is taken before podman binds it. This counts attempts, not retries:
/// 3 means the first attempt plus 2 retries.
const PORT_ATTEMPTS: u32 = 3;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("capsule unavailable: {0}")]
    Unavailable(String),

    #[error("capsule did not become ready: {0}")]
    NotReady(String),

    #[error("this capsule is headless and has no desktop UI")]
    NoDesktop,

    #[error("backend error: {0}")]
    Backend(String),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The desktop resolution the capsule runs at, as `WIDTHxHEIGHTxDEPTH` for Xvfb.
///
/// This is the local spec, not the wire payload: the sidecar's `/api/info` answer is
/// `sidecar_client::ScreenInfo` (width/height plus the display name, no depth). `Input`
/// coordinates use the same pixel grid as [`LinuxCapsule::screenshot`], so a wrong depth or
/// size shows up as misaligned clicks rather than as an error.
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    pub width: u16,
    pub height: u16,
    pub depth: u8,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            depth: 24,
        }
    }
}

impl Screen {
    fn xvfb_spec(&self) -> String {
        format!("{}x{}x{}", self.width, self.height, self.depth)
    }
}

#[derive(Debug, Clone)]
pub struct NetworkSpec {
    pub name: String,
    /// Add `host.containers.internal` pointing at the bridge gateway.
    pub host_access: bool,
}

impl Default for NetworkSpec {
    fn default() -> Self {
        Self {
            name: DEFAULT_NETWORK.to_string(),
            host_access: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PortSpec {
    /// Host port, bound on 127.0.0.1.
    pub host: u16,
    /// Container port.
    pub container: u16,
}

impl PortSpec {
    pub fn new(host: u16, container: u16) -> Self {
        Self { host, container }
    }
}

/// A file written into the session directory and mounted read-only at
/// `/config` inside the container.  `path` is relative to that mount.
#[derive(Debug, Clone)]
pub struct FileSpec {
    pub path: String,
    pub content: Vec<u8>,
}

impl FileSpec {
    /// A file written into the session directory and mounted read-only at `/config`.
    /// `path` must be relative (no `..`, no leading `/`).
    pub fn new(path: impl Into<String>, content: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinuxCapsuleMode {
    /// Xvfb + openbox + sidecar.  Screenshot and input are available.
    #[default]
    Desktop,
    /// No X server and no sidecar.  Only exec/copy/logs are available.
    Headless,
}

impl LinuxCapsuleMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Headless => "headless",
        }
    }

    fn has_desktop(self) -> bool {
        matches!(self, Self::Desktop)
    }
}

/// A host path mounted into the capsule. Created by [`LinuxCapsuleSpec::with_volume`] or by
/// the `*_workspace*` constructors, which are simply `with_volume(workspace, "/home")`.
#[derive(Debug, Clone)]
struct VolumeMount {
    host: std::path::PathBuf,
    container: String,
}

#[derive(Debug, Clone)]
pub struct LinuxCapsuleSpec {
    pub mode: LinuxCapsuleMode,
    pub image: String,
    pub app: Vec<String>,
    pub env: Vec<(String, String)>,
    pub files: Vec<FileSpec>,
    pub screen: Screen,
    pub network: NetworkSpec,
    /// Additional 127.0.0.1 host ports published to the container.
    pub ports: Vec<PortSpec>,
    /// Optional shell script run inside the container before the app starts.
    /// It may install packages, create users or edit files in the writable layer.
    pub setup: Option<String>,
    pub startup_timeout: Duration,
    /// Extra time to let the application map its first window after the
    /// sidecar and setup are ready.  Defaults to 250 ms; set to zero if the
    /// caller prefers to poll the screen itself.
    pub settle: Duration,
    /// Host directories mounted into the capsule.
    volumes: Vec<VolumeMount>,
    /// Extra podman labels, used for lifecycle cleanup.
    pub labels: Vec<(String, String)>,
}

/// The container environment this library writes or relies on, and therefore does not let a
/// caller set. `build_create_args` appends the caller's `spec.env` *after* its own `-e`
/// entries, and podman takes the last `-e` for a repeated key, so a key in this list would
/// end up with the caller's value:
///
/// - Written by `build_create_args` itself (the token through `--env-file`):
///   - `LINUX_CAPSULE_MODE`, `DISPLAY` and `LINUX_CAPSULE_SCREEN`: the mode and the X display
///     the entrypoint and the sidecar read, and the screen size `Input` coordinates are
///     derived from;
///   - `LINUX_CAPSULE_TOKEN`: the sidecar bearer token the host authenticates with;
///   - `LINUX_CAPSULE_STARTUP_TIMEOUT`: the budget the entrypoint waits for the X socket
///     with, which has to stay equal to `spec.startup_timeout` (`create` waits with the same
///     value).
/// - Defaults of the sidecar itself, which the library never passes:
///   - `LINUX_CAPSULE_ADDR`: the address the sidecar binds (`0.0.0.0:8099`). A caller's value
///     would be the only one, and `127.0.0.1:...` makes the sidecar unreachable through the
///     forward the host publishes;
///   - `LINUX_CAPSULE_ALLOW_ANONYMOUS`: turns the sidecar's token check off when set. A caller
///     must not be able to weaken the capsule's only credential.
const RESERVED_ENV_KEYS: &[&str] = &[
    "LINUX_CAPSULE_MODE",
    "LINUX_CAPSULE_TOKEN",
    "LINUX_CAPSULE_SCREEN",
    "LINUX_CAPSULE_STARTUP_TIMEOUT",
    "LINUX_CAPSULE_ADDR",
    "LINUX_CAPSULE_ALLOW_ANONYMOUS",
    "DISPLAY",
];

impl LinuxCapsuleSpec {
    fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() {
            return Err(Error::InvalidRequest("image must not be empty".into()));
        }
        if self.screen.width == 0 || self.screen.height == 0 {
            return Err(Error::InvalidRequest(
                "screen dimensions must be > 0".into(),
            ));
        }
        if !matches!(self.screen.depth, 16 | 24 | 32) {
            return Err(Error::InvalidRequest(
                "screen depth must be 16, 24 or 32".into(),
            ));
        }
        if self.network.name.trim().is_empty() {
            return Err(Error::InvalidRequest(
                "network name must not be empty".into(),
            ));
        }
        if self.startup_timeout.is_zero() {
            return Err(Error::InvalidRequest("startup_timeout must be > 0".into()));
        }
        for port in &self.ports {
            if port.host == 0 || port.container == 0 {
                return Err(Error::InvalidRequest(
                    "port numbers must be non-zero".into(),
                ));
            }
        }
        for file in &self.files {
            validate_relative(&file.path)?;
        }
        for (key, _) in &self.env {
            if key.trim().is_empty() {
                return Err(Error::InvalidRequest("env names must not be empty".into()));
            }
            // Refused rather than silently overridden: overwriting the token makes
            // `wait_ready` answer 401 until `startup_timeout` and report "the capsule did not
            // become ready", overwriting the screen makes the real resolution differ from
            // `spec.screen`, which `Input` coordinates are computed from.
            if let Some(reserved) = RESERVED_ENV_KEYS
                .iter()
                .find(|reserved| reserved.eq_ignore_ascii_case(key))
            {
                return Err(Error::InvalidRequest(format!(
                    "env {reserved} is set by the capsule and cannot be overridden"
                )));
            }
        }
        Ok(())
    }
}

impl Screen {
    pub fn new(width: u16, height: u16, depth: u8) -> Self {
        Self {
            width,
            height,
            depth,
        }
    }
}

// `LinuxCapsuleSpec` is a public struct with public fields and a `Default`; the setters
// below mirror those fields so a spec can be written as one chain. `desktop()` / `headless()`
// use `LinuxCapsuleSpec::default()` and only override `mode` and `app`.
impl LinuxCapsuleSpec {
    /// Switch between desktop (Xvfb + sidecar) and headless (no X) mode.
    pub fn with_mode(mut self, mode: LinuxCapsuleMode) -> Self {
        self.mode = mode;
        self
    }

    /// Use another image tag than `DEFAULT_IMAGE` (`install.sh --image <tag>`).
    pub fn with_image(mut self, image: impl Into<String>) -> Self {
        self.image = image.into();
        self
    }

    /// Join another Podman network than `DEFAULT_NETWORK`. This only sets the name;
    /// [`NetworkSpec::host_access`] has to be assigned on the field.
    pub fn with_network(mut self, name: impl Into<String>) -> Self {
        self.network.name = name.into();
        self
    }

    /// Command the container runs (`sleep infinity` when empty).
    pub fn with_app(mut self, app: Vec<String>) -> Self {
        self.app = app;
        self
    }

    /// Add one container environment variable. Keys in `RESERVED_ENV_KEYS` are refused by
    /// `validate` (see [`LinuxCapsule::create_with_spec`]).
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Add one file written into the private session directory and mounted at `/config`.
    pub fn with_file(mut self, file: FileSpec) -> Self {
        self.files.push(file);
        self
    }

    /// Set the desktop resolution (desktop mode only).
    pub fn with_screen(mut self, screen: Screen) -> Self {
        self.screen = screen;
        self
    }

    /// Publish one more `127.0.0.1:<host>` port to `<container>`.
    pub fn with_port(mut self, port: PortSpec) -> Self {
        self.ports.push(port);
        self
    }

    /// Script run inside the container before the app starts (see the field docs).
    pub fn with_setup(mut self, setup: impl Into<String>) -> Self {
        self.setup = Some(setup.into());
        self
    }

    /// How long `create` (and the container's entrypoint) may take to become ready; this
    /// value is also handed to the container as `LINUX_CAPSULE_STARTUP_TIMEOUT`.
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// Extra time to let the application map its first window after the sidecar and setup
    /// are ready (see the field docs).
    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// Extra Podman labels, written as `--label key=value` and used for lifecycle cleanup.
    pub fn with_labels(mut self, labels: Vec<(String, String)>) -> Self {
        self.labels = labels;
        self
    }

    /// Mount a host directory at `container` (for example `workspace` at `/home`).
    pub fn with_volume(
        mut self,
        host: impl Into<std::path::PathBuf>,
        container: impl Into<String>,
    ) -> Self {
        self.volumes.push(VolumeMount {
            host: host.into(),
            container: container.into(),
        });
        self
    }
}

impl Default for LinuxCapsuleSpec {
    fn default() -> Self {
        Self {
            mode: LinuxCapsuleMode::default(),
            image: DEFAULT_IMAGE.to_string(),
            app: Vec::new(),
            env: Vec::new(),
            files: Vec::new(),
            screen: Screen::default(),
            network: NetworkSpec::default(),
            ports: Vec::new(),
            setup: None,
            startup_timeout: Duration::from_secs(30),
            settle: Duration::from_millis(250),
            volumes: Vec::new(),
            labels: Vec::new(),
        }
    }
}

fn validate_relative(path: &str) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::InvalidRequest("file path must not be empty".into()));
    }
    let path = Path::new(path);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(Error::InvalidRequest(format!(
            "file path must stay under /config: {}",
            path.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    Move {
        x: i16,
        y: i16,
    },
    Click {
        x: i16,
        y: i16,
        #[serde(default = "default_button")]
        button: u8,
    },
    Scroll {
        x: i16,
        y: i16,
        delta: i32,
    },
    Key {
        key: String,
    },
    Text {
        text: String,
    },
}

fn default_button() -> u8 {
    1
}

/// Result of [`LinuxCapsule::exec`]: the exit status and the raw stdout/stderr bytes.
///
/// `status` is `None` when the process was killed by a signal; [`Self::success`] is only
/// true for exit code 0.
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ExecOutput {
    pub fn stdout_string(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_string(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

/// A running capsule. Created with [`LinuxCapsule::desktop`], [`LinuxCapsule::headless`],
/// their `*_with_image*` variants, or [`LinuxCapsule::create_with_spec`]; always call
/// [`LinuxCapsule::close`] (or drop it) to stop and remove the container.
pub struct LinuxCapsule {
    name: String,
    podman: podman::Podman,
    sidecar: Option<sidecar_client::SidecarClient>,
    session_dir: PathBuf,
    closed: bool,
}

impl LinuxCapsule {
    /// Desktop capsule with a terminal window (`xterm`) already running.
    pub async fn desktop() -> Result<Self> {
        Self::create(LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Desktop,
            app: vec!["xterm".to_string()],
            ..LinuxCapsuleSpec::default()
        })
        .await
    }

    /// Headless capsule kept alive with `sleep infinity`.
    pub async fn headless() -> Result<Self> {
        Self::create(LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Headless,
            app: Vec::new(),
            ..LinuxCapsuleSpec::default()
        })
        .await
    }

    /// Headless capsule using a specific base image.
    pub async fn headless_with_image(image: impl Into<String>) -> Result<Self> {
        Self::create(LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Headless,
            image: image.into(),
            app: Vec::new(),
            ..LinuxCapsuleSpec::default()
        })
        .await
    }

    /// Headless capsule using a specific base image with a persistent host
    /// directory mounted at `/home`. The directory is created if missing and
    /// survives container replacement.
    ///
    /// This is the shorthand for
    /// `LinuxCapsuleSpec::default().with_volume(workspace, "/home")` in headless mode.
    /// `workspace` is not a fixed path: `with_volume` can mount the same host directory
    /// anywhere.
    pub async fn headless_with_image_and_workspace(
        image: impl Into<String>,
        workspace: impl Into<std::path::PathBuf>,
    ) -> Result<Self> {
        Self::headless_with_image_workspace_and_labels(image, workspace, Vec::new()).await
    }

    /// Headless capsule with a persistent `/home` directory (a `with_volume(workspace,
    /// "/home")` mount) and extra labels.
    pub async fn headless_with_image_workspace_and_labels(
        image: impl Into<String>,
        workspace: impl Into<std::path::PathBuf>,
        labels: Vec<(String, String)>,
    ) -> Result<Self> {
        Self::headless_with_image_workspace_labels_and_volumes(image, workspace, labels, Vec::new())
            .await
    }

    /// Headless capsule with a persistent `/home` and caller-provided extra
    /// `(host, container)` volume mounts.
    pub async fn headless_with_image_workspace_labels_and_volumes(
        image: impl Into<String>,
        workspace: impl Into<std::path::PathBuf>,
        labels: Vec<(String, String)>,
        extra_volumes: Vec<(std::path::PathBuf, String)>,
    ) -> Result<Self> {
        let mut volumes = vec![VolumeMount {
            host: workspace.into(),
            container: "/home".to_string(),
        }];
        volumes.extend(
            extra_volumes
                .into_iter()
                .map(|(host, container)| VolumeMount { host, container }),
        );
        Self::create(LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Headless,
            image: image.into(),
            volumes,
            labels,
            ..LinuxCapsuleSpec::default()
        })
        .await
    }

    /// Desktop capsule with a persistent `/home` directory (a `with_volume(workspace,
    /// "/home")` mount) and extra labels. Screenshot and input are available through the
    /// desktop sidecar.
    pub async fn desktop_with_image_workspace_and_labels(
        image: impl Into<String>,
        workspace: impl Into<std::path::PathBuf>,
        labels: Vec<(String, String)>,
    ) -> Result<Self> {
        Self::desktop_with_image_workspace_labels_and_volumes(image, workspace, labels, Vec::new())
            .await
    }

    /// Desktop capsule with a persistent `/home` and caller-provided extra
    /// `(host, container)` volume mounts.
    pub async fn desktop_with_image_workspace_labels_and_volumes(
        image: impl Into<String>,
        workspace: impl Into<std::path::PathBuf>,
        labels: Vec<(String, String)>,
        extra_volumes: Vec<(std::path::PathBuf, String)>,
    ) -> Result<Self> {
        let mut volumes = vec![VolumeMount {
            host: workspace.into(),
            container: "/home".to_string(),
        }];
        volumes.extend(
            extra_volumes
                .into_iter()
                .map(|(host, container)| VolumeMount { host, container }),
        );
        Self::create(LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Desktop,
            image: image.into(),
            app: Vec::new(),
            volumes,
            labels,
            ..LinuxCapsuleSpec::default()
        })
        .await
    }

    /// Create a capsule and wait until it is ready.
    ///
    /// This single call:
    /// - ensures the Podman network exists;
    /// - verifies the base image is present;
    /// - writes `spec.files` into a private session directory and mounts it at
    ///   `/config` (read-only);
    /// - creates and starts the container with isolation defaults;
    /// - Desktop: waits for the sidecar to answer `/health`;
    /// - Headless: waits for the container state to become `running`;
    /// - both: waits for the setup sentinel when `spec.setup` is set.
    ///
    /// On failure every partial resource is removed before the error returns.
    pub async fn create_with_spec(spec: LinuxCapsuleSpec) -> Result<Self> {
        Self::create(spec).await
    }

    // The `create` path behind the public constructors: validate, ensure network/image,
    // materialise the session directory, retry a lost host port, then wait for readiness.
    async fn create(spec: LinuxCapsuleSpec) -> Result<Self> {
        spec.validate()?;
        let podman = podman::Podman::discover()?;
        podman.ensure_network(&spec.network.name).await?;
        podman.ensure_image(&spec.image).await?;

        let gateway = if spec.network.host_access {
            podman
                .network_gateway(&spec.network.name)
                .await
                .ok()
                .flatten()
        } else {
            None
        };

        for volume in &spec.volumes {
            // Volume hosts may be directories (workspace) or files (cargo
            // lock files). Only create a directory when the host is not an
            // existing file.
            if !volume.host.is_file() {
                tokio::fs::create_dir_all(&volume.host).await?;
            }
        }

        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("linux-capsule-{}", &id[..ID_LEN]);
        let token = uuid::Uuid::new_v4().simple().to_string();
        let session_dir = std::env::temp_dir().join(format!("linux-capsule-{id}"));
        tokio::fs::create_dir_all(&session_dir).await?;
        // /tmp is disk-backed per session. A 64 MB tmpfs is too small for
        // cloning Arche repositories or running builds there.
        tokio::fs::create_dir_all(session_dir.join("tmp")).await?;

        write_private_file(
            &session_dir.join(ENV_FILE),
            &format!("LINUX_CAPSULE_TOKEN={token}\n"),
        )
        .await?;

        for file in &spec.files {
            let destination = session_dir.join(&file.path);
            if let Some(parent) = destination.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(&destination, &file.content).await?;
        }

        // The host port a desktop capsule publishes is probed with `free_port()`
        // and only bound later, by `podman start`: the two steps are not atomic,
        // so the port can be taken in between - by another capsule created at the
        // same moment (`services/agentd` creates one per agent, concurrently), or
        // by any process on the host. Retrying with a fresh port keeps that race
        // from failing the capsule; `browser-capsule` retries for the same reason.
        let mut attempt = 0u32;
        let sidecar = loop {
            attempt += 1;
            let host_port = if spec.mode.has_desktop() {
                Some(free_port()?)
            } else {
                None
            };
            let args = build_create_args(
                &spec,
                &name,
                host_port,
                &session_dir,
                &id,
                gateway.as_deref(),
            );

            if let Err(error) = podman.create(&args).await {
                let _ = tokio::fs::remove_dir_all(&session_dir).await;
                return Err(error);
            }
            if let Err(error) = podman.start(&name).await {
                let _ = podman.force_remove(&name).await;
                if attempt < PORT_ATTEMPTS && is_port_conflict(&error.to_string()) {
                    continue;
                }
                let _ = tokio::fs::remove_dir_all(&session_dir).await;
                return Err(error);
            }

            let sidecar = if spec.mode.has_desktop() {
                let client = sidecar_client::SidecarClient::new(
                    host_port.expect("desktop capsule has a sidecar port"),
                    token.clone(),
                );
                if let Err(error) = client.wait_ready(spec.startup_timeout).await {
                    let logs = podman.logs(&name).await.unwrap_or_default();
                    let _ = podman.force_remove(&name).await;
                    let _ = tokio::fs::remove_dir_all(&session_dir).await;
                    return Err(Error::NotReady(format!(
                        "{error}\n--- container logs ---\n{logs}"
                    )));
                }
                // `/api/info` used to have no reader at all: the sidecar
                // published the geometry of its display and nothing on the host
                // side ever asked. Reading it once here records what the
                // screenshots and input coordinates refer to.
                match client.info().await {
                    Ok(info) => tracing::info!(
                        width = info.width,
                        height = info.height,
                        display = %info.display,
                        "desktop capsule ready"
                    ),
                    Err(error) => tracing::warn!(
                        error = %error,
                        "desktop capsule did not report its screen geometry"
                    ),
                }
                Some(client)
            } else {
                if let Err(error) = wait_running(&podman, &name, spec.startup_timeout).await {
                    let logs = podman.logs(&name).await.unwrap_or_default();
                    let _ = podman.force_remove(&name).await;
                    let _ = tokio::fs::remove_dir_all(&session_dir).await;
                    return Err(Error::NotReady(format!(
                        "{error}\n--- container logs ---\n{logs}"
                    )));
                }
                None
            };
            break sidecar;
        };

        // The entrypoint starts the sidecar before the app command, so the
        // sidecar can be healthy while a setup script is still running.  The
        // setup wrapper writes a sentinel file when it is done; wait for it so
        // that create() returns a configured, ready capsule.
        if spec.setup.is_some() {
            let deadline = Instant::now() + spec.startup_timeout;
            loop {
                let done = podman
                    .exec(&name, &["test", "-f", "/run/linux-capsule-setup-done"])
                    .await;
                if matches!(done, Ok(ref output) if output.success()) {
                    break;
                }
                if Instant::now() >= deadline {
                    let logs = podman.logs(&name).await.unwrap_or_default();
                    let _ = podman.force_remove(&name).await;
                    let _ = tokio::fs::remove_dir_all(&session_dir).await;
                    return Err(Error::NotReady(format!(
                        "setup did not finish within {:?}\n--- container logs ---\n{logs}",
                        spec.startup_timeout
                    )));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        if !spec.settle.is_zero() {
            tokio::time::sleep(spec.settle).await;
        }

        Ok(Self {
            name,
            podman,
            sidecar,
            session_dir,
            closed: false,
        })
    }

    /// Container name. It resolves on the shared capsule network, so another
    /// capsule can reach services by this hostname.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// PNG bytes of the current desktop. Desktop mode only: a headless capsule returns
    /// [`Error::NoDesktop`].
    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        self.sidecar
            .as_ref()
            .ok_or(Error::NoDesktop)?
            .screenshot()
            .await
    }

    /// Send one mouse or keyboard event. This is the only input method;
    /// the [`Input`] variants cover move, click, scroll, key and text.
    pub async fn input(&self, input: Input) -> Result<()> {
        self.sidecar
            .as_ref()
            .ok_or(Error::NoDesktop)?
            .input(&input)
            .await
    }

    /// Run a shell script inside the capsule with `sh -c`.
    pub async fn exec(&self, script: &str) -> Result<ExecOutput> {
        self.podman.exec(&self.name, &["sh", "-c", script]).await
    }

    /// Like [`Self::exec`], but `on_line(stream, line)` runs for each output
    /// line while the command is still running.
    pub async fn exec_streaming<F>(&self, script: &str, on_line: F) -> Result<ExecOutput>
    where
        F: Fn(&str, &str) + Send + Sync + 'static,
    {
        self.podman
            .exec_streaming(&self.name, &["sh", "-c", script], on_line)
            .await
    }

    /// Copy one host file or directory (`local`) into the container at `container_path`.
    ///
    /// `podman cp` semantics apply: `container_path` is the destination path itself, and a
    /// directory has to exist or be created by the copy. A non-UTF-8 `local` path is
    /// rejected with [`Error::InvalidRequest`].
    pub async fn upload(&self, local: &Path, container_path: &str) -> Result<()> {
        let source = local
            .to_str()
            .ok_or_else(|| Error::InvalidRequest("local path is not UTF-8".into()))?;
        let destination = format!("{}:{container_path}", self.name);
        self.podman.copy(source, &destination).await
    }

    /// Copy `container_path` out of the container to `local`.
    ///
    /// `local` is the destination path (not a directory to place the file in); the same
    /// non-UTF-8 rule as [`Self::upload`] applies.
    pub async fn download(&self, container_path: &str, local: &Path) -> Result<()> {
        let destination = local
            .to_str()
            .ok_or_else(|| Error::InvalidRequest("local path is not UTF-8".into()))?;
        let source = format!("{}:{container_path}", self.name);
        self.podman.copy(&source, destination).await
    }

    /// Close the capsule: stop and remove the container, then delete the
    /// session directory.
    pub async fn close(mut self) -> Result<()> {
        self.podman.stop(&self.name).await?;
        self.podman.force_remove(&self.name).await?;
        let _ = tokio::fs::remove_dir_all(&self.session_dir).await;
        self.closed = true;
        Ok(())
    }
}

impl Drop for LinuxCapsule {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // Bounded and synchronous: a thread spawned from `Drop` and never joined is killed
        // when the process exits, which leaves a running container (and its published sidecar
        // port) behind. `Podman::force_remove_blocking` owns the command line and the "already
        // gone is success" rule, and gives up waiting after its bound instead of parking this
        // thread behind a wedged podman.
        let _ = self.podman.force_remove_blocking(&self.name);
        let _ = std::fs::remove_dir_all(&self.session_dir);
    }
}

/// Name of the 0600 file in the session directory that carries the sidecar token.
const ENV_FILE: &str = "capsule.env";

fn build_create_args(
    spec: &LinuxCapsuleSpec,
    name: &str,
    host_port: Option<u16>,
    session_dir: &Path,
    id: &str,
    gateway: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "create".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--label".to_string(),
        "linux-capsule.managed=true".to_string(),
        "--label".to_string(),
        format!("linux-capsule.session={id}"),
        "--network".to_string(),
        spec.network.name.clone(),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--security-opt".to_string(),
        "no-new-privileges".to_string(),
        // The entrypoint is `sleep infinity` after it hands off to the app;
        // as PID 1 it does not reap the short-lived processes that `exec`
        // leaves behind. A long agent run accumulated 510 zombies and then
        // every new fork in the container failed with EAGAIN. `--init` adds a
        // tiny reaper as PID 1, which adopts and reaps those children.
        "--init".to_string(),
        "--pids-limit".to_string(),
        "512".to_string(),
        "--memory".to_string(),
        "8192m".to_string(),
        "--cpus".to_string(),
        "2".to_string(),
        "--tmpfs".to_string(),
        "/run:rw,size=64m".to_string(),
        "-e".to_string(),
        format!("LINUX_CAPSULE_MODE={}", spec.mode.as_str()),
        // The entrypoint waits for the X socket with this budget, so the capsule cannot give
        // up on its desktop before (or long after) the host stops waiting for it.
        "-e".to_string(),
        format!(
            "LINUX_CAPSULE_STARTUP_TIMEOUT={}",
            spec.startup_timeout.as_secs().max(1)
        ),
    ];

    for (key, value) in &spec.labels {
        args.push("--label".to_string());
        args.push(format!("{key}={value}"));
    }

    if spec.mode.has_desktop() {
        args.push("-e".to_string());
        args.push("DISPLAY=:99".to_string());
        args.push("-e".to_string());
        args.push(format!("LINUX_CAPSULE_SCREEN={}", spec.screen.xvfb_spec()));
        // The sidecar token is the capsule's only credential, and `podman create`'s argv is
        // world readable through `/proc/<pid>/cmdline`: it goes into a 0600 file that podman
        // reads instead of onto the command line.
        args.push("--env-file".to_string());
        args.push(session_dir.join(ENV_FILE).to_string_lossy().into_owned());
        if let Some(port) = host_port {
            args.push("-p".to_string());
            args.push(format!("127.0.0.1:{port}:8099"));
        }
    }

    if spec.network.host_access {
        args.push("--add-host".to_string());
        args.push(format!(
            "host.containers.internal:{}",
            gateway.unwrap_or("host-gateway")
        ));
    }
    for (key, value) in &spec.env {
        args.push("-e".to_string());
        args.push(format!("{key}={value}"));
    }
    for port in &spec.ports {
        args.push("-p".to_string());
        args.push(format!("127.0.0.1:{}:{}", port.host, port.container));
    }
    args.push("-v".to_string());
    args.push(format!("{}/tmp:/tmp:rw", session_dir.display()));
    if !spec.files.is_empty() {
        args.push("-v".to_string());
        args.push(format!("{}:/config:ro", session_dir.display()));
    }
    for volume in &spec.volumes {
        args.push("-v".to_string());
        args.push(format!("{}:{}:rw", volume.host.display(), volume.container));
    }

    let app: Vec<String> = if spec.app.is_empty() {
        vec!["sleep".to_string(), "infinity".to_string()]
    } else {
        spec.app.clone()
    };

    args.push(spec.image.clone());
    if let Some(setup) = &spec.setup {
        args.push("sh".to_string());
        args.push("-c".to_string());
        args.push(format!(
            "set -e\n{setup}\ntouch /run/linux-capsule-setup-done\nexec \"$@\""
        ));
        args.push("linux-capsule-app".to_string());
        args.extend(app);
    } else {
        args.extend(app);
    }
    args
}

/// Write a credential file only this user can read.
async fn write_private_file(path: &Path, content: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::write(path, content).await?;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
    Ok(())
}

async fn wait_running(podman: &podman::Podman, name: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let last = match podman.status(name).await {
            Ok(state) if state == "running" => return Ok(()),
            Ok(state) if state == "exited" || state == "dead" => {
                return Err(Error::NotReady(format!(
                    "capsule exited during startup (state {state})"
                )));
            }
            Ok(state) => state,
            Err(error) => error.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(Error::NotReady(format!(
                "capsule did not reach running within {timeout:?} (last state: {last})"
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether a `podman start` failure is the host port being taken between this
/// capsule's probe and podman's bind; only that failure is worth another port.
fn is_port_conflict(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("port is already allocated")
        || message.contains("address already in use")
        || message.contains("bind: address already in use")
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_escape_config() {
        assert!(validate_relative("../etc/passwd").is_err());
        assert!(validate_relative("/etc/passwd").is_err());
        assert!(validate_relative("").is_err());
    }

    #[test]
    fn accepts_nested_relative_paths() {
        assert!(validate_relative("conf/app.json").is_ok());
        assert!(validate_relative("a/b/c").is_ok());
    }

    /// The container environment this library sets must not be overwritable through
    /// `with_env`: podman takes the last `-e`, so a token the library did not mint made
    /// `wait_ready` answer 401 until `startup_timeout`, and an overridden screen size made the
    /// real resolution differ from the `spec.screen` that `Input` coordinates come from.
    #[test]
    fn reserved_environment_is_refused() {
        let error = LinuxCapsuleSpec::default()
            .with_env("LINUX_CAPSULE_TOKEN", "x")
            .validate()
            .expect_err("a reserved env key must be refused");
        assert!(error.to_string().contains("LINUX_CAPSULE_TOKEN"));
        let error = LinuxCapsuleSpec::default()
            .with_env("DISPLAY", ":1")
            .validate()
            .expect_err("DISPLAY is set by the capsule");
        assert!(error.to_string().contains("DISPLAY"));
        for key in [
            "LINUX_CAPSULE_STARTUP_TIMEOUT",
            "LINUX_CAPSULE_ADDR",
            "LINUX_CAPSULE_ALLOW_ANONYMOUS",
            "linux_capsule_startup_timeout",
        ] {
            let error = LinuxCapsuleSpec::default()
                .with_env(key, "1")
                .validate()
                .expect_err("a key the capsule sets itself must be refused");
            assert!(error.to_string().contains("set by the capsule"), "{error}");
        }
        assert!(LinuxCapsuleSpec::default()
            .with_env("APP_MODE", "test")
            .validate()
            .is_ok());
    }

    #[test]
    fn empty_app_is_allowed() {
        assert!(LinuxCapsuleSpec::default().validate().is_ok());
    }

    /// The spec fields `desktop()` / `headless()` leave at their defaults used to be write-only
    /// in the docs: nothing could set `files`, `setup`, `ports`, `env`, `screen` or `settle`, so
    /// those paths never ran and were never tested. `LinuxCapsuleSpec` is public now, and this
    /// pins that the values reach the podman command line.
    #[test]
    fn spec_fields_reach_the_create_args() {
        let spec = LinuxCapsuleSpec::default()
            .with_env("GIT_TOKEN", "secret")
            .with_file(FileSpec::new("gitconfig", b"[user]\n".to_vec()))
            .with_port(PortSpec::new(18080, 80))
            .with_screen(Screen::new(1024, 768, 24))
            .with_setup("apt-get install -y git")
            .with_labels(vec![("team".into(), "design".into())]);
        let args = build_create_args(
            &spec,
            "linux-capsule-test",
            Some(1234),
            Path::new("/tmp/session"),
            "id",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-e GIT_TOKEN=secret"), "{joined}");
        assert!(joined.contains("-p 127.0.0.1:18080:80"), "{joined}");
        assert!(joined.contains("-v /tmp/session:/config:ro"), "{joined}");
        assert!(
            joined.contains("LINUX_CAPSULE_SCREEN=1024x768x24"),
            "{joined}"
        );
        assert!(joined.contains("--label team=design"), "{joined}");
        assert!(joined.contains("apt-get install -y git"), "{joined}");
        assert!(joined.contains("/run/linux-capsule-setup-done"), "{joined}");
    }

    #[test]
    fn create_args_have_isolation_and_network_defaults() {
        let spec = LinuxCapsuleSpec {
            app: vec!["xterm".into()],
            ..LinuxCapsuleSpec::default()
        };
        let args = build_create_args(
            &spec,
            "linux-capsule-test",
            Some(1234),
            Path::new("/tmp/session"),
            "id",
            Some("10.89.0.1"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("LINUX_CAPSULE_MODE=desktop"));
        assert!(joined.contains("--cap-drop ALL"));
        assert!(joined.contains("--security-opt no-new-privileges"));
        assert!(joined.contains("--init"));
        assert!(joined.contains("--pids-limit 512"));
        assert!(joined.contains("--memory 8192m"));
        assert!(joined.contains("--cpus 2"));
        assert!(joined.contains("-v /tmp/session/tmp:/tmp:rw"));
        assert!(!joined.contains("/tmp:rw,size=64m"));
        assert!(joined.contains("127.0.0.1:1234:8099"));
        assert!(joined.contains("host.containers.internal:10.89.0.1"));
        assert!(
            joined.contains("--env-file /tmp/session/capsule.env"),
            "{joined}"
        );
        assert!(!joined.contains("LINUX_CAPSULE_TOKEN="), "{joined}");
        assert!(
            joined.contains("LINUX_CAPSULE_STARTUP_TIMEOUT="),
            "{joined}"
        );
        assert_eq!(args.last().unwrap(), "xterm");
    }

    #[test]
    fn workspace_volume_is_mounted_read_write() {
        let spec = LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Headless,
            volumes: vec![VolumeMount {
                host: Path::new("/home/agent/homespaces/one").to_path_buf(),
                container: "/home".to_string(),
            }],
            ..LinuxCapsuleSpec::default()
        };
        let args = build_create_args(
            &spec,
            "linux-capsule-test",
            None,
            Path::new("/tmp/session"),
            "id",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-v /home/agent/homespaces/one:/home:rw"));
    }

    #[test]
    fn headless_args_have_no_display_or_sidecar_port() {
        let spec = LinuxCapsuleSpec {
            mode: LinuxCapsuleMode::Headless,
            ..LinuxCapsuleSpec::default()
        };
        let args = build_create_args(
            &spec,
            "linux-capsule-test",
            None,
            Path::new("/tmp/session"),
            "id",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("LINUX_CAPSULE_MODE=headless"));
        assert!(!joined.contains("DISPLAY="));
        assert!(!joined.contains("8099"));
        assert!(!joined.contains("--env-file"), "{joined}");
        assert_eq!(args.last().unwrap(), "infinity");
    }

    /// The Containerfile's dependency-cache layer writes placeholder sources for every
    /// `[[bin]]` in the manifest before it builds: a declared bin without a placeholder
    /// makes `cargo build` fail while it parses the manifest, so `podman build` died in
    /// its first `RUN` and `install.sh` had no working build path. This is the check that
    /// does not need podman.
    #[test]
    fn containerfile_has_a_placeholder_for_every_bin() {
        let manifest = include_str!("../Cargo.toml");
        let containerfile = include_str!("../images/linux-capsule/Containerfile");
        let mut bins = Vec::new();
        for line in manifest.lines() {
            if let Some(path) = line.trim().strip_prefix("path = ") {
                if let Some(path) = path.trim().strip_prefix('"') {
                    if let Some(path) = path.strip_suffix('"') {
                        if path.starts_with("src/bin/") {
                            bins.push(path.to_string());
                        }
                    }
                }
            }
        }
        assert!(!bins.is_empty(), "no [[bin]] path found in Cargo.toml");
        for bin in bins {
            assert!(
                containerfile.contains(&bin),
                "Containerfile placeholder layer does not create {bin}: {containerfile}"
            );
        }
    }

    #[test]
    fn setup_wraps_the_app() {
        let spec = LinuxCapsuleSpec {
            app: vec!["xterm".into()],
            setup: Some("echo setup".into()),
            ..LinuxCapsuleSpec::default()
        };
        let args = build_create_args(
            &spec,
            "name",
            Some(1234),
            Path::new("/tmp/session"),
            "id",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("exec \"$@\""));
        assert!(joined.contains("linux-capsule-app"));
        assert_eq!(args.last().unwrap(), "xterm");
    }
}
