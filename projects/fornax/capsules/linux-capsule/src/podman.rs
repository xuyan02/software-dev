use crate::{Error, ExecOutput, Result};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;

/// Answer `Ok` for a podman call that did its job or found nothing left to do, and
/// carry the failure otherwise.
///
/// `force_remove`/`stop` used to drop the exit status, so `LinuxCapsule::close()`
/// reported success and set `closed = true` (which disables the `Drop` fallback) while
/// the container, its name and its published sidecar port stayed on the host.
fn gone_or_ok(output: std::process::Output, what: &str, name: &str) -> Result<()> {
    gone_or_ok_stderr(
        output.status.success(),
        &String::from_utf8_lossy(&output.stderr),
        what,
        name,
    )
}

fn gone_or_ok_stderr(success: bool, stderr: &str, what: &str, name: &str) -> Result<()> {
    if success {
        return Ok(());
    }
    let lowered = stderr.to_lowercase();
    if lowered.contains("no such container") || lowered.contains("no such object") {
        return Ok(());
    }
    Err(Error::Backend(format!(
        "podman {what} {name}: {}",
        stderr.trim()
    )))
}

/// How long `Drop`'s synchronous removal may hold its thread.
const REMOVE_WAIT: Duration = Duration::from_secs(5);

/// How many trailing log lines `logs` asks podman for. A number, like `MAX_LOG_BYTES`
/// below: the call site converts it to the string `podman logs --tail` expects.
const LOG_TAIL_LINES: u32 = 200;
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
        if let Some(path) = std::env::var_os("LINUX_CAPSULE_PODMAN") {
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
            "install Podman (run install.sh) or set LINUX_CAPSULE_PODMAN".into(),
        ))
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
        // Idempotent for a container that is already gone, but not silent about the
        // rest: podman answers non-zero for "no such container" (the case this has to
        // tolerate) and for "could not stop it" (the case `close()` must report).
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

    /// Synchronous `rm -f`, for `Drop`.
    ///
    /// `Drop` cannot `.await`, so this is the one removal path that blocks - but only for a
    /// bounded time: after [`REMOVE_WAIT`] the `podman rm -f` child is left running detached
    /// (it still removes the container) and the caller returns. How a container is removed
    /// stays owned by this module; `Drop` does not build podman invocations of its own, and
    /// spawning a thread there is not an option - it is killed when the process exits.
    pub fn force_remove_blocking(&self, name: &str) -> Result<()> {
        let mut child = std::process::Command::new(&self.program)
            .args(["rm", "-f", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Error::Backend(format!("failed to run podman: {error}")))?;
        let deadline = std::time::Instant::now() + REMOVE_WAIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
                    }
                    return gone_or_ok_stderr(status.success(), &stderr, "rm -f", name);
                }
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                // Detach: the child keeps running on its own and finishes the removal.
                Ok(None) => return Ok(()),
                Err(error) => {
                    return Err(Error::Backend(format!(
                        "failed to wait for podman: {error}"
                    )));
                }
            }
        }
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

    pub async fn exec(&self, name: &str, argv: &[&str]) -> Result<ExecOutput> {
        let mut args = vec!["exec".to_string(), name.to_string()];
        args.extend(argv.iter().map(|value| value.to_string()));
        let output = self.output_allow_failure(&args).await?;
        Ok(ExecOutput {
            status: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    /// Run exec and invoke `on_line(stream, line)` for every output line as it
    /// arrives. The full output is still returned when the command exits.
    pub async fn exec_streaming<F>(
        &self,
        name: &str,
        argv: &[&str],
        on_line: F,
    ) -> Result<ExecOutput>
    where
        F: Fn(&str, &str) + Send + Sync + 'static,
    {
        let on_line = Arc::new(on_line);
        let mut command = Command::new(&self.program);
        command
            .args(["exec", name])
            .args(argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| Error::Backend(format!("failed to run podman: {error}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Backend("podman stdout is unavailable".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Backend("podman stderr is unavailable".into()))?;
        let (stdout, stderr, status) = tokio::join!(
            read_stream(stdout, "stdout", Arc::clone(&on_line)),
            read_stream(stderr, "stderr", on_line),
            child.wait(),
        );
        let stdout =
            stdout.map_err(|error| Error::Backend(format!("read podman stdout: {error}")))?;
        let stderr =
            stderr.map_err(|error| Error::Backend(format!("read podman stderr: {error}")))?;
        let status = status.map_err(|error| Error::Backend(format!("wait for podman: {error}")))?;
        Ok(ExecOutput {
            status: status.code(),
            stdout,
            stderr,
        })
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.output(&["cp".into(), from.into(), to.into()]).await?;
        Ok(())
    }

    pub async fn status(&self, name: &str) -> Result<String> {
        let output = self
            .output(&[
                "inspect".into(),
                "--format".into(),
                "{{.State.Status}}".into(),
                name.into(),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub async fn ensure_network(&self, name: &str) -> Result<()> {
        // Idempotent on purpose: `LinuxCapsule::create` calls this for every
        // capsule and several capsules can be created at the same time.  Two
        // creators that both see a missing network make one `network create`
        // fail with "already exists", which is a success for a capability whose
        // whole job is "the network exists".
        if self.network_exists(name).await? {
            return Ok(());
        }
        let output = self
            .output_allow_failure(&["network".into(), "create".into(), name.into()])
            .await?;
        if output.status.success() || self.network_exists(name).await? {
            return Ok(());
        }
        Err(Error::Backend(format!(
            "podman network create {name}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }

    async fn network_exists(&self, name: &str) -> Result<bool> {
        let output = self
            .output_allow_failure(&["network".into(), "exists".into(), name.into()])
            .await?;
        Ok(output.status.success())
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

    /// Return the IPv4 gateway of a Podman network, if it can be discovered.
    ///
    /// Podman 3.x and 4.x expose different JSON shapes (CNI vs netavark), so
    /// this walks the value recursively for a `gateway` field.  The library
    /// uses it to write `host.containers.internal` on versions that do not
    /// understand the `host-gateway` keyword.
    pub async fn network_gateway(&self, name: &str) -> Result<Option<String>> {
        let output = self
            .output_allow_failure(&["network".into(), "inspect".into(), name.into()])
            .await?;
        if !output.status.success() {
            return Ok(None);
        }
        let value: serde_json::Value = match serde_json::from_slice(&output.stdout) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        Ok(find_gateway(&value))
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
        if arg.starts_with("LINUX_CAPSULE_TOKEN=") {
            out.push("LINUX_CAPSULE_TOKEN=***".to_string());
        } else {
            out.push(arg.clone());
        }
    }
    out.join(" ")
}

fn find_gateway(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(gateway)) = map.get("gateway") {
                if gateway.parse::<std::net::Ipv4Addr>().is_ok() {
                    return Some(gateway.clone());
                }
            }
            for value in map.values() {
                if let Some(found) = find_gateway(value) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(values) => {
            for value in values {
                if let Some(found) = find_gateway(value) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

async fn read_stream<R>(
    reader: R,
    stream: &'static str,
    on_line: Arc<impl Fn(&str, &str) + Send + Sync>,
) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut all = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {
                all.extend_from_slice(&line);
                on_line(
                    stream,
                    String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']),
                );
            }
            Err(error) => return Err(error),
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_netavark_gateway() {
        let value = serde_json::json!([{
            "subnets": [{ "subnet": "10.89.0.0/24", "gateway": "10.89.0.1" }]
        }]);
        assert_eq!(find_gateway(&value), Some("10.89.0.1".to_string()));
    }

    #[test]
    fn finds_cni_gateway() {
        let value = serde_json::json!([{
            "plugins": [{
                "type": "bridge",
                "ipam": { "ranges": [[{ "subnet": "10.88.0.0/16", "gateway": "10.88.0.1" }]] }
            }]
        }]);
        assert_eq!(find_gateway(&value), Some("10.88.0.1".to_string()));
    }

    #[test]
    fn ignores_ipv6_gateway() {
        let value = serde_json::json!([{
            "subnets": [{ "gateway": "fd00::1" }]
        }]);
        assert_eq!(find_gateway(&value), None);
    }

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
