//! A small, opinionated browser capsule.
//!
//! Chromium runs inside a rootless Podman container with remote debugging
//! enabled. The host library talks to it over the Chrome DevTools Protocol for
//! navigation, screenshots and input.
//!
//! It is not a hard security boundary: containers share the host kernel. Use a
//! microVM if the workload is adversarial.
//!
//! # Known boundary: the CDP port has no authentication
//!
//! `create()` publishes Chromium's DevTools endpoint on `127.0.0.1:<random>`, and Chromium has
//! no way to require a credential on it: `--remote-debugging-port` accepts a bind address and a
//! port, nothing else. Loopback is not a per-process namespace - every local account can connect
//! to `127.0.0.0/8` - so on a host with other users, anything that scans local ports finds this
//! endpoint and can drive the browser: `Runtime.evaluate`, `Page.navigate` and
//! `Network.getAllCookies` read the pages the capsule visited and the cookies they hold, and the
//! same page-tree is what the agent is operating while acting for a user.
//!
//! Closing it needs a hop that *can* authenticate, which is why it is not closed here: put a
//! token-checking relay in the image in front of Chromium (`images/browser-capsule/entrypoint.sh`
//! currently relays with plain `socat`) and publish the relay instead, or run the capsule under a
//! dedicated, single-user host or user. Until one of those is in place, only run this capsule on a
//! host whose other local accounts are trusted, and do not point it at pages whose session state
//! belongs to a real user. The `linux-capsule` sidecar port is the contrast: it carries a bearer
//! token (`projects/fornax/capsules/linux-capsule/src/lib.rs`, `LINUX_CAPSULE_TOKEN`).

mod cdp;
mod podman;

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_IMAGE: &str = "localhost/browser-capsule:1";
/// Viewport the container is started with, as `WIDTHxHEIGHT` in device pixels
/// (`--force-device-scale-factor=1`), so screenshot pixel coordinates and [`Input`]
/// coordinates are the same. The image's own fallback
/// (`images/browser-capsule/entrypoint.sh`) carries the same value for a `podman run` that
/// bypasses this crate; they have to be changed together.
const VIEWPORT: &str = "1280x800";
/// How many hex characters of a UUID are kept for a container name and for an owner token.
/// 12 hex digits (48 bits) is plenty to keep concurrent capsules on one host apart while
/// staying readable in `podman ps` and in the labels.
const ID_LEN: usize = 12;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on one readiness probe, so `STARTUP_TIMEOUT` is a bound on `create()`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// The label every container this crate creates carries, whose value is `true`.
///
/// Like [`OWNER_LABEL`] it is the label's key and not a whole `key=value` pair: the value is
/// given where the label is written ([`build_create_args`]) and where it is filtered on
/// (`Podman::managed_containers`), so the two constants cannot be used two different ways.
const MANAGED_LABEL: &str = "browser-capsule.managed";
/// The label that names who owns a container: `{pid}:{token}`. The managed label alone
/// cannot tell a leftover from a capsule another `create()` is using.
const OWNER_LABEL: &str = "browser-capsule.owner";

fn live_tokens() -> &'static Mutex<HashSet<String>> {
    static LIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

fn new_owner() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let token = &id[..ID_LEN];
    live_tokens()
        .lock()
        .expect("lock poisoned")
        .insert(token.to_string());
    format!("{}:{token}", std::process::id())
}

fn forget_owner(owner: &str) {
    let Some((_, token)) = owner.split_once(':') else {
        return;
    };
    live_tokens().lock().expect("lock poisoned").remove(token);
}

/// Whether the process that created a container this process did not create is gone, i.e.
/// whether the container is a leftover that may be reclaimed. `true` means "nobody is using
/// it any more"; an owner that cannot be read at all counts as gone.
fn owner_is_gone(owner: &str) -> bool {
    let Some((pid, token)) = owner.split_once(':') else {
        return true;
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return true;
    };
    if token.is_empty() {
        return true;
    }
    if pid == std::process::id() {
        return !live_tokens().lock().expect("lock poisoned").contains(token);
    }
    // The owner runs in the same pid namespace as this process, so its pid being absent is
    // what makes the container a leftover. (`pid` reuse after the owner exited can keep a
    // leftover alive; that is the safe direction - a container another process is using is
    // never removed - and the alternative, treating a live pid as gone, deleted the capsule
    // of a concurrently running process.)
    !std::path::Path::new(&format!("/proc/{pid}")).exists()
}
/// Host port collisions are retried: the free-port probe and podman's bind are not atomic.
const PORT_ATTEMPTS: u8 = 3;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("capsule unavailable: {0}")]
    Unavailable(String),

    #[error("capsule did not become ready: {0}")]
    NotReady(String),

    /// The host port this capsule asked for was taken between the free-port probe and the
    /// bind. Its own variant so `create` retries on this and on nothing else.
    #[error("host port in use: {0}")]
    PortInUse(String),

    #[error("backend error: {0}")]
    Backend(String),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// One mouse or keyboard event for [`BrowserCapsule::input`].
///
/// Coordinates are CSS pixels inside the viewport the capsule was created with
/// (`VIEWPORT`), i.e. the same pixel grid as the PNG [`BrowserCapsule::screenshot`]
/// returns (`deviceScaleFactor=1`). The origin is the top-left corner.
#[derive(Debug, Clone)]
pub enum Input {
    /// Move the pointer to `(x, y)` without pressing a button.
    Move { x: i32, y: i32 },
    /// Click at `(x, y)`. `button` uses the CDP/DOM numbering: `1` left, `2` middle,
    /// `3` right; any other value is rejected with [`Error::InvalidRequest`].
    Click { x: i32, y: i32, button: u8 },
    /// Turn the wheel at `(x, y)`. `delta` is counted in wheel clicks (not pixels): a
    /// positive value scrolls down. The CDP layer multiplies it by 100.
    Scroll { x: i32, y: i32, delta: i32 },
    /// Press and release one named key. Single characters are inserted as text; longer
    /// names must be one of the names `cdp::key_def` knows (`Return`, `Tab`, `Left`,
    /// `F5`, ...). Unknown names are rejected with [`Error::InvalidRequest`].
    Key { key: String },
    /// Insert `text` as a single `Input.insertText` event (no key events are synthesised).
    Text { text: String },
}

pub struct BrowserCapsule {
    name: String,
    podman: podman::Podman,
    cdp: cdp::Cdp,
    /// Value of `OWNER_LABEL` this capsule wrote, released on close/drop.
    owner: String,
    closed: bool,
}

impl BrowserCapsule {
    /// Start Chromium in a fresh container. It begins at `about:blank`.
    pub async fn create() -> Result<Self> {
        Self::create_with_image(DEFAULT_IMAGE).await
    }

    /// Same as [`BrowserCapsule::create`] but with an explicit image tag: `install.sh --image`
    /// (and `IMAGE`) build the tag the operator names, and this is how that image is used.
    pub async fn create_with_image(image: &str) -> Result<Self> {
        let podman = podman::Podman::discover()?;
        podman.ensure_image(image).await?;
        // Reclaim containers an earlier run left behind. Until this ran nothing read the
        // managed label: a capsule whose `Drop` thread never finished (the thread was not
        // joined and the process exited) kept a running container on a host port, and the
        // next `create()` could pick that port and fail with a port conflict.
        match podman.managed_containers().await {
            Ok(leftovers) => {
                for (name, owner) in leftovers {
                    let stale = match owner.as_deref() {
                        Some(owner) => owner_is_gone(owner),
                        None => true,
                    };
                    if stale {
                        let _ = podman.force_remove(&name).await;
                    }
                }
            }
            Err(error) => {
                eprintln!("warning: cannot list leftover browser capsules: {error}");
            }
        }

        let mut last_error = None;
        for _ in 0..PORT_ATTEMPTS {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let name = format!("browser-capsule-{}", &id[..ID_LEN]);
            let port = free_port()?;
            let owner = new_owner();
            let args = build_create_args(&name, image, port, &owner);

            if let Err(error) = podman.create(&args).await {
                forget_owner(&owner);
                return Err(error);
            }
            match podman.start(&name).await {
                Ok(()) => return Self::finish_create(podman, name, port, owner).await,
                Err(error) => {
                    let _ = podman.force_remove(&name).await;
                    forget_owner(&owner);
                    // `free_port` only observed that the port was free; podman binds it at
                    // `start`. Another process can take it in between, and the failure is
                    // podman's "port already in use" - retry with another port instead of
                    // reporting it as a capsule error.
                    if matches!(error, Error::PortInUse(_)) {
                        last_error = Some(error);
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Error::Backend("could not bind a host port".into())))
    }

    async fn finish_create(
        podman: podman::Podman,
        name: String,
        port: u16,
        owner: String,
    ) -> Result<Self> {
        let ready = wait_for_cdp(port, STARTUP_TIMEOUT).await;
        if let Err(error) = ready {
            let logs = podman.logs(&name).await.unwrap_or_default();
            let _ = podman.force_remove(&name).await;
            forget_owner(&owner);
            return Err(Error::NotReady(format!(
                "{error}\n--- container logs ---\n{logs}"
            )));
        }

        let cdp = match cdp::Cdp::connect(port).await {
            Ok(cdp) => cdp,
            Err(error) => {
                let logs = podman.logs(&name).await.unwrap_or_default();
                let _ = podman.force_remove(&name).await;
                forget_owner(&owner);
                return Err(Error::NotReady(format!(
                    "{error}\n--- container logs ---\n{logs}"
                )));
            }
        };

        if let Err(error) = cdp.send("Page.enable", serde_json::json!({})).await {
            let _ = podman.force_remove(&name).await;
            forget_owner(&owner);
            return Err(error);
        }

        Ok(Self {
            name,
            podman,
            cdp,
            owner,
            closed: false,
        })
    }

    pub async fn navigate(&self, url: &str) -> Result<()> {
        self.cdp.navigate(url).await
    }

    /// PNG screenshot of the current viewport.
    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        self.cdp.screenshot().await
    }

    /// Send one input event (a click is one call and synthesises move/press/release
    /// internally). Coordinates and units are documented on [`Input`].
    pub async fn input(&self, input: Input) -> Result<()> {
        self.cdp.input(input).await
    }

    /// Stop and remove the browser container.
    ///
    /// The capsule is only marked closed when both steps succeeded. A failed removal
    /// therefore leaves `closed` false, so [`Drop`] runs `force_remove_blocking` once more
    /// instead of skipping the cleanup while the container and its host port stay behind.
    pub async fn close(mut self) -> Result<()> {
        let stopped = self.podman.stop(&self.name).await;
        let removed = self.podman.force_remove(&self.name).await;
        if close_completed(&stopped, &removed) {
            self.closed = true;
        }
        forget_owner(&self.owner);
        stopped?;
        removed
    }
}

/// Whether `close` may disable the [`Drop`] fallback: only when the container is really
/// gone (both `podman stop` and `podman rm -f` succeeded, or reported "already gone").
fn close_completed(stopped: &Result<()>, removed: &Result<()>) -> bool {
    stopped.is_ok() && removed.is_ok()
}

impl Drop for BrowserCapsule {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // Removed here, not on a spawned thread: a thread spawned from `Drop` and never
        // joined is killed when the process exits, and what it was removing - a running
        // container with a host port - stayed behind with no record. How a container is
        // removed is owned by `Podman` (one command line, one "already gone is success"
        // table), and the wait is bounded so a wedged podman cannot park this thread for
        // minutes; after the bound the removal child is left running detached.
        let _ = self.podman.force_remove_blocking(&self.name);
        forget_owner(&self.owner);
    }
}

/// Arguments for the tests, with an owner of their own; production code passes the owner it
/// registered ([`build_create_args`]).
#[cfg(test)]
fn create_args_for_test(name: &str, image: &str, host_port: u16) -> Vec<String> {
    build_create_args(name, image, host_port, &new_owner())
}

/// The `podman create` arguments of one capsule, with `owner` written as its label.
///
/// This is the one place the two labels are written: the managed one the listing filters on
/// and the owner one it reads back.
fn build_create_args(name: &str, image: &str, host_port: u16, owner: &str) -> Vec<String> {
    vec![
        "create".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--label".to_string(),
        format!("{MANAGED_LABEL}=true"),
        "--label".to_string(),
        format!("{OWNER_LABEL}={owner}"),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--security-opt".to_string(),
        "no-new-privileges".to_string(),
        "--pids-limit".to_string(),
        "512".to_string(),
        "--memory".to_string(),
        "2048m".to_string(),
        "--cpus".to_string(),
        "2".to_string(),
        "--shm-size".to_string(),
        "1g".to_string(),
        "--tmpfs".to_string(),
        "/tmp:rw,size=256m".to_string(),
        "--tmpfs".to_string(),
        "/run:rw,size=64m".to_string(),
        "-e".to_string(),
        format!("BROWSER_CAPSULE_VIEWPORT={VIEWPORT}"),
        "-p".to_string(),
        format!("127.0.0.1:{host_port}:9223"),
        image.to_string(),
    ]
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

async fn wait_for_cdp(port: u16, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let url = format!("http://127.0.0.1:{port}/json/version");
    // One request has to be able to fail on its own: `reqwest` sets no timeout by
    // default, so a port that accepts the connection and then stops answering made
    // this loop wait for ever and `STARTUP_TIMEOUT` never fired, leaving the container
    // (and its host port) behind. The client is shared so the 100 ms poll does not
    // build ~300 of them.
    let client = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|error| Error::Backend(format!("cannot build the CDP probe client: {error}")))?;
    loop {
        let probe = tokio::time::timeout(PROBE_TIMEOUT, client.get(&url).send());
        match probe.await {
            Err(_) => {
                if Instant::now() >= deadline {
                    return Err(Error::NotReady(format!(
                        "CDP did not answer within {PROBE_TIMEOUT:?}"
                    )));
                }
            }
            Ok(result) => match result {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) => {
                    if Instant::now() >= deadline {
                        return Err(Error::NotReady(format!(
                            "CDP returned {}",
                            response.status()
                        )));
                    }
                }
                Err(_) => {
                    if Instant::now() >= deadline {
                        return Err(Error::NotReady("CDP endpoint did not become ready".into()));
                    }
                }
            },
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_have_isolation_and_cdp_port() {
        let args = create_args_for_test("browser-capsule-test", DEFAULT_IMAGE, 1234);
        let joined = args.join(" ");
        assert!(joined.contains("--cap-drop ALL"));
        assert!(joined.contains("--security-opt no-new-privileges"));
        assert!(joined.contains("--pids-limit 512"));
        assert!(joined.contains("--memory 2048m"));
        assert!(joined.contains("--cpus 2"));
        assert!(joined.contains("--shm-size 1g"));
        assert!(joined.contains("127.0.0.1:1234:9223"));
        // The labels are written from the key constants, so the listing that filters on the
        // managed one and reads the owner one sees exactly what `create` wrote.
        assert!(
            joined.contains("--label browser-capsule.managed=true"),
            "{joined}"
        );
        assert!(
            joined.contains("--label browser-capsule.owner="),
            "{joined}"
        );
        assert_eq!(args.last().unwrap(), DEFAULT_IMAGE);
    }

    /// `close` used to set `closed = true` before looking at the two results, so a real
    /// `podman rm -f` failure turned the `Drop` fallback off and left the container (and
    /// its published host port) on the host. The decision is a pure function so the
    /// failing combination is pinned without a podman.
    #[test]
    fn close_is_not_marked_closed_when_removal_failed() {
        assert!(close_completed(&Ok(()), &Ok(())));
        let removal_failed = Err(Error::Backend("podman rm -f: device busy".into()));
        assert!(!close_completed(&Ok(()), &removal_failed));
        let stop_failed = Err(Error::Backend("podman stop: no such container".into()));
        assert!(!close_completed(&stop_failed, &Ok(())));
        assert!(!close_completed(
            &stop_failed,
            &Err(Error::Backend("x".into()))
        ));
    }
}
