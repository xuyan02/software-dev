use crate::{Error, Result, MANAGED_LABEL, OWNER_LABEL};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// `Ok` when podman did the job or had nothing left to do, the failure otherwise.
fn gone_or_ok(output: std::process::Output, what: &str, name: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
    if stderr.contains("no such container") || stderr.contains("no such object") {
        return Ok(());
    }
    Err(Error::Backend(format!(
        "podman {what} {name}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

#[derive(Clone)]
pub struct Podman {
    program: PathBuf,
}

impl Podman {
    pub fn discover() -> Result<Self> {
        if let Some(path) = std::env::var_os("BROWSER_CAPSULE_PODMAN") {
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
            "install Podman (run install.sh) or set BROWSER_CAPSULE_PODMAN".into(),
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
                redact(args),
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

    pub async fn stop(&self, name: &str) -> Result<()> {
        // `close()` relies on these two answers: dropping the exit status made it report
        // success (and set `closed = true`, which turns off the `Drop` fallback) while the
        // container was still there. "no such container" is the only tolerated failure.
        let output = self
            .output_allow_failure(&["stop".into(), "-t".into(), "2".into(), name.into()])
            .await?;
        gone_or_ok(output, "stop", name)
    }

    pub async fn force_remove(&self, name: &str) -> Result<()> {
        let output = self
            .output_allow_failure(&["rm".into(), "-f".into(), name.into()])
            .await?;
        gone_or_ok(output, "rm -f", name)
    }

    pub async fn logs(&self, name: &str) -> Result<String> {
        let output = self
            .output_allow_failure(&["logs".into(), name.into()])
            .await?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.ends_with('\n') && !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        Ok(text)
    }

    /// Name and owner label of every container this crate created and that is still on this
    /// host. The owner says whether anyone still needs it; the managed label only says this
    /// crate made it.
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

fn redact(args: &[String]) -> String {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push("***".to_string());
            redact_next = false;
            continue;
        }
        if arg == "-e" || arg == "--env" {
            out.push(arg.clone());
            redact_next = true;
            continue;
        }
        out.push(arg.clone());
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_env_values() {
        let args = vec![
            "create".to_string(),
            "-e".to_string(),
            "SECRET=value".to_string(),
        ];
        assert_eq!(redact(&args), "create -e ***");
    }
}
