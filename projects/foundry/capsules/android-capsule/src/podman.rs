use crate::{Error, Result, MANAGED_LABEL, OWNER_LABEL};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// How many trailing log lines `logs` asks podman for.
const LOG_TAIL_LINES: &str = "200";
/// How many bytes of a container log a failure message may carry.
const MAX_LOG_BYTES: usize = 16 * 1024;

/// Keep only the end of a log, cutting at a character and line boundary.
fn tail_log(text: String) -> String {
    if text.len() <= MAX_LOG_BYTES {
        return text;
    }
    let mut start = text.len() - MAX_LOG_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(newline) = text[start..].find('\n') {
        start += newline + 1;
    }
    format!(
        "[log truncated to the last {MAX_LOG_BYTES} bytes]\n{}",
        &text[start..]
    )
}

#[derive(Clone)]
pub struct Podman {
    program: PathBuf,
}

impl Podman {
    pub fn discover() -> Result<Self> {
        if let Some(path) = std::env::var_os("ANDROID_CAPSULE_PODMAN") {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Ok(Self { program: path });
            }
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&paths) {
                let candidate = directory.join("podman");
                if candidate.is_file() {
                    return Ok(Self { program: candidate });
                }
            }
        }
        for candidate in ["/usr/bin/podman", "/usr/local/bin/podman", "/bin/podman"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return Ok(Self { program: path });
            }
        }
        Err(Error::Unavailable(
            "install Podman (run install.sh) or set ANDROID_CAPSULE_PODMAN".into(),
        ))
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    async fn output(&self, args: &[String]) -> Result<std::process::Output> {
        let output = self.output_allow_failure(args).await?;
        if !output.status.success() {
            return Err(Error::Backend(format!(
                "{}: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output)
    }

    async fn output_allow_failure(&self, args: &[String]) -> Result<std::process::Output> {
        Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|error| Error::Backend(format!("failed to run podman: {error}")))
    }

    pub async fn create(&self, args: &[String]) -> Result<()> {
        self.output(args).await?;
        Ok(())
    }

    pub async fn start(&self, name: &str) -> Result<()> {
        self.output(&["start".into(), name.into()]).await?;
        Ok(())
    }

    /// Stop the container. A container that is already gone is not an error; any other
    /// failure is. `output_allow_failure` only reports "podman could not be spawned", so a
    /// non-zero exit used to be dropped here: `close()` returned `Ok(())` (and `Drop` stopped
    /// trying) while the container, its 4 GB limit and its port mapping were still there.
    pub async fn stop(&self, name: &str) -> Result<()> {
        let output = self
            .output_allow_failure(&["stop".into(), "-t".into(), "2".into(), name.into()])
            .await?;
        Self::check_cleanup(&["stop", name], &output)
    }

    /// Remove the container, including a running one. Same rule as `stop`: "no such container"
    /// is success, everything else is reported.
    pub async fn force_remove(&self, name: &str) -> Result<()> {
        let output = self
            .output_allow_failure(&["rm".into(), "-f".into(), name.into()])
            .await?;
        Self::check_cleanup(&["rm", "-f", name], &output)
    }

    /// Whether podman's complaint amounts to "there is nothing left to clean up".
    ///
    /// The phrasings are the ones podman uses across versions and backends, and they are
    /// matched case-insensitively. `browser-capsule` has the same table (`gone_or_ok`);
    /// the two capsules have no shared crate, so the lists must be kept in step by hand:
    /// a message one of them accepts and the other does not makes the same podman answer
    /// read as cleanup success in one capsule and as a failure in the other.
    const ALREADY_GONE: &[&str] = &[
        "no such container",
        "no such object",
        "no container with name or id",
        "does not exist",
    ];

    fn check_cleanup(args: &[&str], output: &std::process::Output) -> Result<()> {
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lowered = stderr.to_lowercase();
        let missing = Self::ALREADY_GONE
            .iter()
            .any(|phrase| lowered.contains(phrase));
        if missing {
            return Ok(());
        }
        let stderr = stderr.trim();
        Err(Error::Backend(format!(
            "podman {}: {stderr}",
            args.join(" ")
        )))
    }

    /// Tail of a container's log, for failure messages.
    ///
    /// `podman logs` has no size limit, and this is read on the failure path - the moment a
    /// container's log is longest (a stuck build, an emulator that never booted). Reading the
    /// whole stream into memory and copying it into the returned string made the peak memory
    /// of a failed start depend on how much the container printed. Only the tail is useful for
    /// diagnosis, so ask podman for the last lines and cap what is kept.
    pub async fn logs(&self, name: &str) -> Result<String> {
        let output = self
            .output_allow_failure(&[
                "logs".into(),
                "--tail".into(),
                LOG_TAIL_LINES.to_string(),
                name.into(),
            ])
            .await?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.ends_with('\n') && !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        Ok(tail_log(text))
    }

    /// Names of the containers this crate created and that are still on this
    /// host, found by the label `build_create_args` puts on every one of them.
    ///
    /// The label is what makes a container left behind recognisable: a capsule
    /// that dies by a signal, or a process that exits before its `Drop` thread
    /// finished, leaves a running container on a fixed host port, and nothing
    /// else on the host records that it belongs to this capsule.
    /// Name and owner label of every container this crate created and that is still on this
    /// host.
    ///
    /// The owner (`{pid}:{token}`) is what lets the caller keep a capsule another `create()`
    /// of the same process is using: the label alone says "this crate made it", not "nobody
    /// needs it".
    pub async fn managed_containers(&self) -> Result<Vec<(String, Option<String>)>> {
        let output = self
            .output_allow_failure(&[
                "ps".into(),
                "-a".into(),
                "--filter".into(),
                format!("label={MANAGED_LABEL}"),
                "--format".into(),
                format!("{{{{.Names}}}}\t{{{{.Label \"{OWNER_LABEL}\"}}}}"),
            ])
            .await?;
        if !output.status.success() {
            return Err(Error::Backend(format!(
                "podman ps: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| match line.split_once('\t') {
                Some((name, owner)) if !owner.trim().is_empty() => {
                    (name.trim().to_owned(), Some(owner.trim().to_owned()))
                }
                Some((name, _)) => (name.trim().to_owned(), None),
                None => (line.to_owned(), None),
            })
            .collect())
    }

    pub async fn ensure_image(&self, image: &str) -> Result<()> {
        let exists = self
            .output_allow_failure(&["image".into(), "exists".into(), image.into()])
            .await?;
        if !exists.status.success() {
            return Err(Error::Unavailable(format!(
                "image {image} is missing; run install.sh or `podman pull {image}`"
            )));
        }
        Ok(())
    }
}
