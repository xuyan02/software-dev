//! Separate capsules for services that the test client must reach.
//!
//! A web/desktop/API artifact often has a server component and a client
//! component. The test agent's own capsule is the client; these tools start
//! the server in its own capsule on the same Podman network, so the client
//! (whatever runs in the agent's capsule) can reach it by container name. The
//! tools are registered by `build_tools` when the role's graph declares the
//! `shell` or `service` capsule (see `build_tools` and `prepare_worker`).

use async_trait::async_trait;
use foundry_agent_runtime::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use linux_capsule::LinuxCapsule;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// `podman exec` has no timeout of its own; a stuck container must not hang the
/// tool call (and the task) forever.
const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Creating a service capsule may pull its image, so it gets the long deadline
/// above; stopping and removing one must not: `podman stop -t 2` plus
/// `podman rm -f` answer in seconds unless podman itself is wedged.
const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Which image a service capsule may run.
///
/// `service_start`'s `image` argument comes from the model, and the capsule it creates mounts
/// the agent's workspace, joins the capsule network and runs whatever entrypoint the image
/// carries. The only image the platform vetted is the exact reference agentd was configured
/// with (`config.shell_image`), so a name the model supplies is accepted only when it is that
/// one: anything else would let a prompt injection pull and run an arbitrary image with the
/// workspace and the network of the project. Surrounding spaces are ignored, but a different
/// tag, repository or digest is refused - a digest pins one manifest of a repository, which
/// need not be the build the platform vetted.
fn image_is_allowed(requested: &str, configured: &str) -> bool {
    requested.trim() == configured.trim()
}

pub struct ServiceCapsules {
    agent_id: String,
    image: String,
    workspace: PathBuf,
    services: Mutex<HashMap<String, Arc<LinuxCapsule>>>,
}

/// Runs `work` under `deadline`, turning a miss into `timeout_message`.
///
/// `podman exec`, `podman create` and `podman stop`/`rm -f` do not take a
/// deadline of their own; a stuck container must not hang the tool call (and
/// the task) forever. The helper is separate so the timeout branch has a test
/// that does not need podman.
async fn with_timeout<T>(
    deadline: std::time::Duration,
    work: impl std::future::Future<Output = Result<T, String>>,
    timeout_message: impl FnOnce() -> String,
) -> Result<T, String> {
    match tokio::time::timeout(deadline, work).await {
        Ok(result) => result,
        Err(_) => Err(timeout_message()),
    }
}

async fn exec_with_timeout(
    capsule: &LinuxCapsule,
    script: &str,
) -> Result<linux_capsule::ExecOutput, String> {
    with_timeout(
        EXEC_TIMEOUT,
        async {
            capsule
                .exec(script)
                .await
                .map_err(|error| error.to_string())
        },
        || {
            format!(
                "podman exec did not finish within {}s",
                EXEC_TIMEOUT.as_secs()
            )
        },
    )
    .await
}

/// Stop and remove a capsule under [`CLOSE_TIMEOUT`].
///
/// `LinuxCapsule::close` runs `podman stop -t 2` and `podman rm -f` without a
/// deadline on this side. On a miss the future is dropped together with the
/// capsule, and `Drop` gives the same `rm -f` a bounded wait, so a wedged podman
/// costs at most the deadline plus that wait instead of parking the worker (and
/// the task heartbeat behind it) forever.
async fn close_with_timeout(capsule: LinuxCapsule) -> Result<(), String> {
    let container = capsule.name().to_string();
    with_timeout(
        CLOSE_TIMEOUT,
        async move { capsule.close().await.map_err(|error| error.to_string()) },
        || close_timeout_message(&container),
    )
    .await
}

fn close_timeout_message(container: &str) -> String {
    format!(
        "podman stop/rm of {container} did not finish within {}s; the container is removed by the drop-time cleanup",
        CLOSE_TIMEOUT.as_secs()
    )
}

impl ServiceCapsules {
    pub fn new(agent_id: String, image: String, workspace: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            agent_id,
            image,
            workspace,
            services: Mutex::new(HashMap::new()),
        })
    }

    async fn start(
        &self,
        project_id: Option<&str>,
        name: &str,
        command: &str,
        port: Option<u16>,
        cwd: Option<&str>,
        image: Option<&str>,
    ) -> Result<Value, String> {
        let handle = service_handle(name)?;
        if self.services.lock().await.contains_key(&handle) {
            return Err(format!("service {handle} already exists"));
        }
        let image = match image {
            Some(requested) if !image_is_allowed(requested, &self.image) => {
                return Err(format!(
                    "service image {requested} is not the image this agent may run ({})",
                    self.image
                ));
            }
            Some(requested) => requested.to_string(),
            None => self.image.clone(),
        };
        // `command` and `cwd` come from the model, just like a `shell` command, so they go
        // through the same rule: every secret this process remembers is removed, URL
        // credentials are removed, and the line is truncated.
        tracing::info!(
            agent_id = %self.agent_id,
            handle = %handle,
            image = %image,
            project = project_id.unwrap_or_default(),
            port = ?port,
            cwd = %crate::redact_log_line(cwd.unwrap_or_default()),
            command = %crate::redact_log_line(command),
            "starting service capsule"
        );
        // Creating the capsule may pull the image; it must not happen under the
        // `services` lock, which `service_stop` needs to reclaim a stuck service.
        //
        // `LinuxCapsule::create` is not cancel-safe: dropping its future after it
        // has run `podman create`/`podman start` leaves the container and the
        // session directory behind, because the `LinuxCapsule` that removes them
        // in `Drop` was never constructed. Running it as its own task means
        // neither the deadline below nor a cancelled tool call can drop a
        // half-built capsule: whichever task receives it either registers it or
        // closes it (and `Drop` removes the container in the timeout branch).
        let workspace = self.workspace.clone();
        let labels = vec![
            ("foundry.agent_id".to_string(), self.agent_id.clone()),
            ("foundry.service".to_string(), handle.clone()),
            (
                "foundry.project".to_string(),
                project_id.unwrap_or_default().to_string(),
            ),
        ];
        let mut creation = tokio::spawn(async move {
            LinuxCapsule::headless_with_image_workspace_and_labels(image, workspace, labels)
                .await
                .map_err(|error| error.to_string())
        });
        let capsule = match tokio::time::timeout(CREATE_TIMEOUT, &mut creation).await {
            Ok(Ok(Ok(capsule))) => capsule,
            Ok(Ok(Err(error))) => {
                tracing::error!(
                    agent_id = %self.agent_id,
                    handle = %handle,
                    error = %error,
                    "service capsule could not be created"
                );
                return Err(error);
            }
            Ok(Err(error)) => {
                tracing::error!(
                    agent_id = %self.agent_id,
                    handle = %handle,
                    error = %error,
                    "service capsule creation task ended"
                );
                return Err(format!("service {handle} capsule creation failed: {error}"));
            }
            Err(_) => {
                // The creation keeps running in its own task, so the capsule it
                // eventually builds has an owner that removes it instead of
                // leaking a container nobody can reach through `service_stop`.
                let agent_id = self.agent_id.clone();
                let cleanup_handle = handle.clone();
                tokio::spawn(async move {
                    match creation.await {
                        Ok(Ok(capsule)) => {
                            let container = capsule.name().to_string();
                            match close_with_timeout(capsule).await {
                                Ok(()) => tracing::warn!(
                                    agent_id = %agent_id,
                                    handle = %cleanup_handle,
                                    container = %container,
                                    "service capsule appeared after its start timed out; removed it"
                                ),
                                Err(error) => tracing::error!(
                                    agent_id = %agent_id,
                                    handle = %cleanup_handle,
                                    container = %container,
                                    error = %error,
                                    "service capsule appeared after its start timed out and could not be removed"
                                ),
                            }
                        }
                        Ok(Err(error)) => tracing::warn!(
                            agent_id = %agent_id,
                            handle = %cleanup_handle,
                            error = %error,
                            "service capsule creation failed after its start timed out"
                        ),
                        Err(error) => tracing::warn!(
                            agent_id = %agent_id,
                            handle = %cleanup_handle,
                            error = %error,
                            "service capsule creation task ended after its start timed out"
                        ),
                    }
                });
                return Err(format!(
                    "service {handle} image was not ready within {}s; the capsule is removed if it still appears",
                    CREATE_TIMEOUT.as_secs()
                ));
            }
        };
        let container = capsule.name().to_string();
        let cwd = cwd
            .map(str::to_string)
            .or_else(|| project_id.map(|_| "/home/project".to_owned()))
            .unwrap_or_else(|| "/home".to_string());
        let log = format!("/tmp/foundry-services/{handle}.log");
        let script = format!(
            "mkdir -p /tmp/foundry-services; cd {cwd}; nohup sh -c {command} > {log} 2>&1 & pid=$!; echo \"$pid\" > /tmp/foundry-services/{handle}.pid; sleep 0.3; if kill -0 \"$pid\" 2>/dev/null; then echo \"started pid=$pid\"; else echo 'service failed to start'; tail -n 100 {log} 2>/dev/null || true; exit 1; fi",
            cwd = quote(&cwd),
            command = quote(command),
            log = quote(&log),
            handle = handle,
        );
        let output = match exec_with_timeout(&capsule, &script).await {
            Ok(output) => output,
            Err(error) => {
                tracing::error!(
                    agent_id = %self.agent_id,
                    handle = %handle,
                    container = %container,
                    error = %error,
                    "service failed to start"
                );
                if let Err(error) = close_with_timeout(capsule).await {
                    tracing::error!(
                        agent_id = %self.agent_id,
                        handle = %handle,
                        container = %container,
                        error = %error,
                        "service capsule could not be removed after a failed start"
                    );
                }
                return Err(format!("service {handle} failed to start: {error}"));
            }
        };
        if !output.success() {
            tracing::error!(
                agent_id = %self.agent_id,
                handle = %handle,
                container = %container,
                status = ?output.status,
                "service command exited without staying up"
            );
            if let Err(error) = close_with_timeout(capsule).await {
                tracing::error!(
                    agent_id = %self.agent_id,
                    handle = %handle,
                    container = %container,
                    error = %error,
                    "service capsule could not be removed after a failed start"
                );
            }
            return Err(format!(
                "service {handle} failed to start:\n{}\n{}",
                output.stdout_string(),
                output.stderr_string()
            ));
        }
        let mut services = self.services.lock().await;
        if services.contains_key(&handle) {
            tracing::error!(
                agent_id = %self.agent_id,
                handle = %handle,
                container = %container,
                "service was started twice at the same time"
            );
            drop(services);
            if let Err(error) = close_with_timeout(capsule).await {
                tracing::error!(
                    agent_id = %self.agent_id,
                    handle = %handle,
                    container = %container,
                    error = %error,
                    "service capsule could not be removed after a duplicate start"
                );
            }
            return Err(format!("service {handle} already exists"));
        }
        services.insert(handle.clone(), Arc::new(capsule));
        tracing::info!(
            agent_id = %self.agent_id,
            handle = %handle,
            container = %container,
            port = ?port,
            "service capsule started"
        );
        Ok(json!({
            "handle": handle,
            "container": container,
            "host": container,
            "port": port,
            "url": port.map(|port| format!("http://{container}:{port}")),
            "log": log,
            "pid_output": output.stdout_string(),
        }))
    }

    async fn status(&self, name: &str) -> Result<String, String> {
        let handle = service_handle(name)?;
        // Clone the handle and release the lock: a stuck `exec` must not block
        // `service_stop`, which is the only way to reclaim the capsule.
        let capsule = {
            let services = self.services.lock().await;
            Arc::clone(
                services
                    .get(&handle)
                    .ok_or_else(|| format!("unknown service {handle}"))?,
            )
        };
        let output = exec_with_timeout(
            capsule.as_ref(),
            &format!(
                "if [ -f /tmp/foundry-services/{handle}.pid ]; then pid=$(cat /tmp/foundry-services/{handle}.pid); if kill -0 \"$pid\" 2>/dev/null; then echo \"running pid=$pid\"; else echo \"stopped pid=$pid\"; fi; else echo not_started; fi; echo '--- log ---'; tail -n 80 /tmp/foundry-services/{handle}.log 2>/dev/null || true"
            ),
        )
        .await?;
        Ok(format!(
            "exit: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.stdout_string(),
            output.stderr_string()
        ))
    }

    async fn logs(&self, name: &str, lines: u64) -> Result<String, String> {
        let handle = service_handle(name)?;
        let capsule = {
            let services = self.services.lock().await;
            Arc::clone(
                services
                    .get(&handle)
                    .ok_or_else(|| format!("unknown service {handle}"))?,
            )
        };
        let output = exec_with_timeout(
            capsule.as_ref(),
            &format!(
                "tail -n {} /tmp/foundry-services/{handle}.log 2>/dev/null || echo 'no log yet'",
                lines.clamp(1, 2000)
            ),
        )
        .await?;
        Ok(output.stdout_string())
    }

    async fn stop(&self, name: &str) -> Result<String, String> {
        let handle = service_handle(name)?;
        let capsule = {
            let mut services = self.services.lock().await;
            let capsule = services
                .remove(&handle)
                .ok_or_else(|| format!("unknown service {handle}"))?;
            // `close` consumes the capsule; a concurrent `status`/`logs` clone is
            // short-lived, so give it a moment rather than leaking the container.
            match Arc::try_unwrap(capsule) {
                Ok(capsule) => capsule,
                Err(shared) => {
                    services.insert(handle.clone(), shared);
                    return Err(format!(
                        "service {handle} is being inspected right now; retry stop"
                    ));
                }
            }
        };
        let container = capsule.name().to_string();
        // `close` runs `podman stop` and `podman rm -f`; the deadline keeps a
        // wedged podman from parking the worker here, and the lock is already
        // released so `service_start`/`status`/`logs` and the retry this
        // function tells the caller to make are not queued behind it.
        if let Err(error) = close_with_timeout(capsule).await {
            tracing::error!(
                agent_id = %self.agent_id,
                handle = %handle,
                container = %container,
                error = %error,
                "service capsule could not be stopped"
            );
            return Err(error);
        }
        tracing::info!(
            agent_id = %self.agent_id,
            handle = %handle,
            container = %container,
            "service capsule stopped"
        );
        Ok(format!("stopped service {handle} ({container})"))
    }
}

pub struct ServiceStartTool {
    services: Arc<ServiceCapsules>,
}

impl ServiceStartTool {
    pub fn new(services: Arc<ServiceCapsules>) -> Self {
        Self { services }
    }
}

#[async_trait]
impl Tool for ServiceStartTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "service_start".to_string(),
            description: "Start a server/backend component in its own capsule on the shared network. Returns a hostname and URL the client capsule can reach."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["name", "command"],
                "properties": {
                    "name": { "type": "string", "description": "Service handle, e.g. backend" },
                    "command": { "type": "string", "description": "Command that starts the server; bind 0.0.0.0" },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "cwd": { "type": "string", "description": "Defaults to /home/<project>/repo" },
                    "image": { "type": "string", "description": "Optional capsule image override" }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let name = required(&arguments, "name")?;
        let command = required(&arguments, "command")?;
        let port = match arguments.get("port") {
            None | Some(Value::Null) => None,
            // `as u16` truncates: `70000` became 4464 and the tool answered
            // "started" with a URL on a port nothing listens on. The schema's
            // bounds are a hint to the model, not a check - the registry hands
            // the arguments over as they are.
            Some(value) => match value.as_u64() {
                Some(port) if (1..=65535).contains(&port) => Some(port as u16),
                _ => {
                    return Err(ToolError::InvalidArguments(format!(
                        "port must be an integer between 1 and 65535, got {value}"
                    )));
                }
            },
        };
        let cwd = arguments.get("cwd").and_then(Value::as_str);
        let image = arguments.get("image").and_then(Value::as_str);
        let value = self
            .services
            .start(
                context.project_id.as_deref(),
                name,
                command,
                port,
                cwd,
                image,
            )
            .await
            .map_err(ToolError::Failed)?;
        Ok(ToolOutput::success(
            serde_json::to_string_pretty(&value).unwrap_or_default(),
        ))
    }
}

pub struct ServiceStatusTool {
    services: Arc<ServiceCapsules>,
}

impl ServiceStatusTool {
    pub fn new(services: Arc<ServiceCapsules>) -> Self {
        Self { services }
    }
}

#[async_trait]
impl Tool for ServiceStatusTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "service_status".to_string(),
            description: "Check a service capsule's process and log tail.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": { "name": { "type": "string" } }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let name = required(&arguments, "name")?;
        let text = self
            .services
            .status(name)
            .await
            .map_err(ToolError::Failed)?;
        Ok(ToolOutput::success(text))
    }
}

pub struct ServiceLogsTool {
    services: Arc<ServiceCapsules>,
}

impl ServiceLogsTool {
    pub fn new(services: Arc<ServiceCapsules>) -> Self {
        Self { services }
    }
}

#[async_trait]
impl Tool for ServiceLogsTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "service_logs".to_string(),
            description: "Read a service capsule log tail.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "lines": { "type": "integer", "minimum": 1, "maximum": 2000, "default": 200 }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let name = required(&arguments, "name")?;
        let lines = arguments
            .get("lines")
            .and_then(Value::as_u64)
            .unwrap_or(200);
        Ok(ToolOutput::success(
            self.services
                .logs(name, lines)
                .await
                .map_err(ToolError::Failed)?,
        ))
    }
}

pub struct ServiceStopTool {
    services: Arc<ServiceCapsules>,
}

impl ServiceStopTool {
    pub fn new(services: Arc<ServiceCapsules>) -> Self {
        Self { services }
    }
}

#[async_trait]
impl Tool for ServiceStopTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "service_stop".to_string(),
            description: "Stop and remove a service capsule.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": { "name": { "type": "string" } }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let name = required(&arguments, "name")?;
        Ok(ToolOutput::success(
            self.services.stop(name).await.map_err(ToolError::Failed)?,
        ))
    }
}

fn required<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
}

fn service_handle(name: &str) -> Result<String, String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid service name {name:?}"));
    }
    Ok(name.to_string())
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_handles_reject_paths_and_spaces() {
        assert_eq!(service_handle("backend").unwrap(), "backend");
        assert_eq!(service_handle("web-api").unwrap(), "web-api");
        assert!(service_handle("../backend").is_err());
        assert!(service_handle("web api").is_err());
        assert!(service_handle("").is_err());
    }

    /// The agent may only run the image agentd was configured with: the model
    /// supplies `image`, and the capsule mounts the workspace and joins the
    /// project network, so any other name would run unvetted code there. A
    /// digest pins one manifest of a repository - it is not the reference the
    /// platform vetted, so a configuration carrying a tag refuses it too.
    #[test]
    fn only_the_configured_image_is_allowed() {
        let configured = "registry/foundry-shell:1";
        assert!(image_is_allowed(configured, configured));
        assert!(image_is_allowed(" registry/foundry-shell:1 ", configured));
        assert!(!image_is_allowed(
            "registry/foundry-shell@sha256:abc",
            configured
        ));
        assert!(!image_is_allowed("other/shell:1", configured));
        assert!(!image_is_allowed("registry/foundry-shell:2", configured));
        assert!(!image_is_allowed("", configured));

        // Digest-pinned configuration: only that digest is the vetted image.
        let pinned = "registry/foundry-shell@sha256:abc";
        assert!(image_is_allowed(pinned, pinned));
        assert!(!image_is_allowed(
            "registry/foundry-shell@sha256:def",
            pinned
        ));
        assert!(!image_is_allowed("registry/foundry-shell:1", pinned));
    }

    fn services(image: &str) -> Arc<ServiceCapsules> {
        ServiceCapsules::new(
            "agent-1".to_string(),
            image.to_string(),
            PathBuf::from("/tmp/foundry-services-test"),
        )
    }

    /// `service_start` checks the image before creating a capsule, so a request
    /// for an unvetted image is refused without podman and without placing
    /// anything on the project network.
    #[tokio::test]
    async fn start_refuses_an_image_the_platform_did_not_configure() {
        let error = services("registry/foundry-shell:1")
            .start(
                Some("project-1"),
                "backend",
                "run-server",
                Some(8080),
                None,
                Some("attacker/image:1"),
            )
            .await
            .expect_err("an unvetted image must be refused");
        assert!(
            error.contains("is not the image this agent may run"),
            "{error}"
        );
    }

    /// Stopping, inspecting or reading the log of a service that was never
    /// started is an error, not a silent success: the task would otherwise
    /// report a cleanup it never did.
    #[tokio::test]
    async fn managing_an_unknown_service_is_an_error() {
        let services = services("registry/foundry-shell:1");
        for error in [
            services.stop("backend").await.expect_err("stop"),
            services.status("backend").await.expect_err("status"),
            services.logs("backend", 10).await.expect_err("logs"),
        ] {
            assert!(error.contains("unknown service backend"), "{error}");
        }
        // A name that could escape the service directory is refused before the
        // map is consulted.
        assert!(
            services
                .stop("../backend")
                .await
                .expect_err("invalid name")
                .contains("invalid service name")
        );
    }

    /// The deadline is what keeps a stuck `podman exec` from hanging the task;
    /// this covers the timeout branch itself, which a podman-backed test could
    /// not reach on a machine without containers.
    #[tokio::test]
    async fn a_stuck_command_hits_the_deadline_with_the_tool_message() {
        let error = with_timeout(
            std::time::Duration::from_millis(1),
            std::future::pending::<Result<(), String>>(),
            || "podman exec did not finish within 120s".to_string(),
        )
        .await
        .expect_err("a command that never finishes must time out");
        assert_eq!(error, "podman exec did not finish within 120s");
    }

    /// `stop` used to await `podman stop` + `podman rm -f` with no deadline at
    /// all, so a wedged container parked the agent forever. The close path now
    /// goes through the same helper with its own message; this covers the
    /// branch a podman-backed test could not reach (a close that never returns).
    #[tokio::test]
    async fn a_stuck_close_hits_its_deadline_with_the_service_message() {
        let error = with_timeout(
            std::time::Duration::from_millis(1),
            std::future::pending::<Result<(), String>>(),
            || close_timeout_message("linux-capsule-abc"),
        )
        .await
        .expect_err("a close that never finishes must time out");
        assert!(
            error.starts_with("podman stop/rm of linux-capsule-abc did not finish within "),
            "{error}"
        );
        assert!(
            error.contains(&CLOSE_TIMEOUT.as_secs().to_string()),
            "{error}"
        );
    }
}
