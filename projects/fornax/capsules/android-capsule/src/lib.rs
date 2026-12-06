//! A small, opinionated Android capsule.
//!
//! The Android emulator runs inside a rootless Podman container with
//! `/dev/kvm` passed through. The host controls it with `adb`: screenshots,
//! touch/key input, APK install and app launch.
//!
//! It is not a hard security boundary: containers share the host kernel. Use a
//! microVM if the workload is adversarial.

mod adb;
mod podman;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const DEFAULT_IMAGE: &str = "localhost/android-capsule:1";
const ADB_PORT: u16 = 5555;
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);
/// Host port collisions are retried: the free-port probe and podman's bind are not atomic.
const PORT_ATTEMPTS: u8 = 3;
/// How many hex characters of a UUID a container name and an owner token keep. 12 hex
/// digits (48 bits) keeps concurrent capsules on one host apart and stays readable in
/// `podman ps` and in the labels.
const ID_LEN: usize = 12;
/// The label every container this crate creates carries, whose value is `true`.
/// `Podman::managed_containers` reads it back to reclaim capsules an earlier run left
/// running.
///
/// Like [`OWNER_LABEL`] it is the label's key and not a whole `key=value` pair: the value is
/// given where the label is written ([`build_create_args`]) and where it is filtered on, so
/// the two constants cannot be used two different ways.
const MANAGED_LABEL: &str = "android-capsule.managed";
/// The label that names who owns a container: `{pid}:{token}`.
///
/// The managed label alone cannot say whether a container is a leftover or a capsule that
/// another `create()` in this very process is using, so reclaiming by label removed live
/// capsules: the second `create()` deleted the first one's container, and the first one
/// then failed with "did not finish booting".
const OWNER_LABEL: &str = "android-capsule.owner";

/// The tokens of the capsules this process is running, so `create` never reclaims one of
/// them (the pid in the label is the same for all of them).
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
        // Our own pid but a token we are not running: an earlier capsule of this process
        // that was dropped without its `rm -f` finishing.
        return !live_tokens().lock().expect("lock poisoned").contains(token);
    }
    // The owner runs in the same pid namespace as this process, so its pid being absent is
    // what makes the container a leftover. (`pid` reuse after the owner exited can keep a
    // leftover alive; that is the safe direction - a container another process is using is
    // never removed - and the alternative, treating a live pid as gone, deleted the capsule
    // of a concurrently running process.)
    !std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("capsule unavailable: {0}")]
    Unavailable(String),

    #[error("capsule did not become ready: {0}")]
    NotReady(String),

    /// One call ran past its own deadline. Distinct from [`Error::NotReady`]: the capsule
    /// may be perfectly usable, but the operation this caller asked for did not answer in
    /// time, and retrying the same operation is not the same decision as waiting for boot.
    #[error("capsule timed out: {0}")]
    Timeout(String),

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

#[derive(Debug, Clone)]
pub enum Input {
    Tap {
        x: i32,
        y: i32,
    },
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
    },
    Text {
        text: String,
    },
    Key {
        key: String,
    },
}

pub struct AndroidCapsule {
    name: String,
    serial: String,
    podman: podman::Podman,
    /// Value of `OWNER_LABEL` this capsule wrote, unregistered on drop/close.
    owner: String,
    closed: bool,
}

impl AndroidCapsule {
    /// Start the emulator and wait until Android reports boot completed.
    pub async fn create() -> Result<Self> {
        Self::create_with_image(DEFAULT_IMAGE).await
    }

    /// Same as [`AndroidCapsule::create`] but with an explicit image tag. `install.sh --image`
    /// (and `IMAGE`) build the tag the operator names, and this is how that image is used: the
    /// container is created from `image` instead of the built-in default.
    pub async fn create_with_image(image: &str) -> Result<Self> {
        let podman = podman::Podman::discover()?;
        podman.ensure_image(image).await?;
        // Reclaim containers an earlier run left behind. Every capsule carries
        // `android-capsule.managed=true`, and until something read the label a
        // capsule whose process died before its `Drop` thread finished (the
        // thread is not joined, and the process exits right after `main`) kept a
        // running emulator on a fixed host port: the next `create()` could pick
        // that port, `podman start` failed with a port conflict, and the label
        // that exists to identify these containers had no consumer at all.
        match podman.managed_containers().await {
            Ok(leftovers) => {
                for (name, owner) in leftovers {
                    let stale = match owner.as_deref() {
                        Some(owner) => owner_is_gone(owner),
                        // A container from a version that wrote no owner: nothing can say
                        // it is in use, and its port is what the next capsule needs.
                        None => true,
                    };
                    if stale {
                        let _ = podman.force_remove(&name).await;
                    }
                }
            }
            Err(error) => {
                // This crate has no logging dependency of its own; a failure to
                // list leftovers must not stop the create, but it must not be
                // silent either.
                eprintln!("warning: cannot list leftover android capsules: {error}");
            }
        }

        let mut last_error = None;
        for _ in 0..PORT_ATTEMPTS {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let name = format!("android-capsule-{}", &id[..ID_LEN]);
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
                    // `start`. Anything else on the host can take it in between, and the failure
                    // is podman's "port already in use" - retry with another port instead of
                    // handing that to the caller as a capsule error.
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
        let serial = format!("127.0.0.1:{port}");
        if let Err(error) = adb::wait_for_device(&serial, BOOT_TIMEOUT).await {
            let logs = podman.logs(&name).await.unwrap_or_default();
            let _ = podman.force_remove(&name).await;
            forget_owner(&owner);
            return Err(Error::NotReady(format!(
                "{error}\n--- container logs ---\n{logs}"
            )));
        }
        if let Err(error) = adb::wait_for_boot(&serial, BOOT_TIMEOUT).await {
            let logs = podman.logs(&name).await.unwrap_or_default();
            let _ = adb::disconnect(&serial).await;
            let _ = podman.force_remove(&name).await;
            forget_owner(&owner);
            return Err(Error::NotReady(format!(
                "{error}\n--- container logs ---\n{logs}"
            )));
        }

        Ok(Self {
            name,
            serial,
            podman,
            owner,
            closed: false,
        })
    }

    /// PNG screenshot of the current Android screen.
    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        adb::screenshot(&self.serial).await
    }

    pub async fn input(&self, input: Input) -> Result<()> {
        match input {
            Input::Tap { x, y } => adb::tap(&self.serial, x, y).await,
            Input::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => adb::swipe(&self.serial, x1, y1, x2, y2, duration_ms).await,
            Input::Text { text } => adb::text(&self.serial, &text).await,
            Input::Key { key } => adb::key(&self.serial, &key).await,
        }
    }

    /// Install an APK from the host (`adb install -r`).
    pub async fn install_apk(&self, local: &Path) -> Result<()> {
        adb::install_apk(&self.serial, local).await
    }

    /// Launch the default launcher activity of a package.
    pub async fn launch(&self, package: &str) -> Result<()> {
        adb::launch(&self.serial, package).await
    }

    /// Stop the emulator and remove the container.
    pub async fn close(mut self) -> Result<()> {
        let _ = adb::emu_kill(&self.serial).await;
        let _ = adb::disconnect(&self.serial).await;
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
/// gone (both `podman stop` and `podman rm -f` succeeded, or reported "already gone"). On a
/// real failure `closed` stays false, so `Drop` gets one more removal attempt instead of
/// leaving the emulator, its host port and `/dev/kvm` behind.
fn close_completed(stopped: &Result<()>, removed: &Result<()>) -> bool {
    stopped.is_ok() && removed.is_ok()
}

impl Drop for AndroidCapsule {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // The owner token is released *after* the removal ran, and the removal is waited
        // for: a thread spawned from `Drop` and never joined is killed when the process
        // exits, and what it was removing - a running emulator with a host port - stayed
        // behind with no record. How a container is removed is owned by `Podman` (one
        // command line, one "already gone is success" table), and the wait is bounded so a
        // wedged podman cannot park this thread for minutes; after the bound the removal
        // child is left running detached. `create()` can also find the leftover through the
        // owner label.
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
        "--device".to_string(),
        "/dev/kvm".to_string(),
        "--shm-size".to_string(),
        "2g".to_string(),
        "--tmpfs".to_string(),
        "/tmp:rw,size=2g".to_string(),
        "--tmpfs".to_string(),
        "/run:rw,size=64m".to_string(),
        "--memory".to_string(),
        "4096m".to_string(),
        "--cpus".to_string(),
        "2".to_string(),
        "--pids-limit".to_string(),
        "1024".to_string(),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--security-opt".to_string(),
        "no-new-privileges".to_string(),
        "-p".to_string(),
        format!("127.0.0.1:{host_port}:{ADB_PORT}"),
        image.to_string(),
    ]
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
    fn build_args_pass_kvm_and_adb_port() {
        let args = create_args_for_test("android-capsule-test", DEFAULT_IMAGE, 1234);
        let joined = args.join(" ");
        assert!(joined.contains("--device /dev/kvm"));
        assert!(joined.contains("--shm-size 2g"));
        assert!(joined.contains("--memory 4096m"));
        assert!(joined.contains("--cpus 2"));
        assert!(joined.contains("--pids-limit 1024"));
        assert!(joined.contains("127.0.0.1:1234:5555"));
        assert!(joined.contains("--cap-drop ALL"));
        // The labels are written from the key constants, so the listing that filters on the
        // managed one and reads the owner one sees exactly what `create` wrote.
        assert!(
            joined.contains("--label android-capsule.managed=true"),
            "{joined}"
        );
        assert!(
            joined.contains("--label android-capsule.owner="),
            "{joined}"
        );
        assert_eq!(args.last().unwrap(), DEFAULT_IMAGE);

        let custom = create_args_for_test(
            "android-capsule-test",
            "localhost/android-capsule:dev",
            1234,
        );
        assert_eq!(custom.last().unwrap(), "localhost/android-capsule:dev");
    }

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
