//! Separate capsules for services that the test client must reach.
//!
//! A web/desktop/API artifact often has a server component and a client
//! component. The test agent's own capsule is the client; these tools start
//! the server in its own capsule on the same Podman network, so the browser or
//! desktop input tools can reach it by container name.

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

/// Which image a service capsule may run.
///
/// `service_start`'s `image` argument comes from the model, and the capsule it creates mounts
/// the agent's workspace, joins the capsule network and runs whatever entrypoint the image
/// carries. The only image the platform vetted is the one agentd was configured with
/// (`config.shell_image`), so a name the model supplies is accepted only when it is that one:
/// anything else would let a prompt injection pull and run an arbitrary image with the
/// workspace and the network of the project. Compared by normalised name so `podman.io/x:1`
/// and `localhost/x:1`-style aliasing does not matter more than it has to.
fn image_is_allowed(requested: &str, configured: &str) -> bool {
    let requested = requested.trim();
    if requested == configured.trim() {
        return true;
    }
    // A digest-pinned reference to the configured repository is the same image.
    match requested.split_once('@') {
        Some((repository, _)) => repository == configured.split('@').next().unwrap_or(configured),
        None => false,
    }
}

pub struct ServiceCapsules {
    agent_id: String,
    image: String,
    workspace: PathBuf,
    services: Mutex<HashMap<String, Arc<LinuxCapsule>>>,
}

async fn exec_with_timeout(
    capsule: &LinuxCapsule,
    script: &str,
) -> Result<linux_capsule::ExecOutput, String> {
    match tokio::time::timeout(EXEC_TIMEOUT, capsule.exec(script)).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err(format!(
            "podman exec did not finish within {}s",
            EXEC_TIMEOUT.as_secs()
        )),
    }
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
        // Creating the capsule may pull the image; it must not happen under the
        // `services` lock, which `service_stop` needs to reclaim a stuck service.
        let capsule = match tokio::time::timeout(
            CREATE_TIMEOUT,
            LinuxCapsule::headless_with_image_workspace_and_labels(
                image,
                self.workspace.clone(),
                vec![
                    ("foundry.agent_id".to_string(), self.agent_id.clone()),
                    ("foundry.service".to_string(), handle.clone()),
                    (
                        "foundry.project".to_string(),
                        project_id.unwrap_or_default().to_string(),
                    ),
                ],
            ),
        )
        .await
        {
            Ok(Ok(capsule)) => capsule,
            Ok(Err(error)) => return Err(error.to_string()),
            Err(_) => return Err(format!("service {handle} image was not ready in time")),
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
        let output = exec_with_timeout(&capsule, &script).await?;
        if !output.success() {
            let _ = capsule.close().await;
            return Err(format!(
                "service {handle} failed to start:\n{}\n{}",
                output.stdout_string(),
                output.stderr_string()
            ));
        }
        let mut services = self.services.lock().await;
        if services.contains_key(&handle) {
            let _ = capsule.close().await;
            return Err(format!("service {handle} already exists"));
        }
        services.insert(handle.clone(), Arc::new(capsule));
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
        // `close` runs `podman stop` and `podman rm -f`, neither of which has a
        // deadline on this side: holding the lock across it would block
        // `service_start`/`status`/`logs` - and the retry this function tells the
        // caller to make - behind a container that is stuck.
        capsule.close().await.map_err(|error| error.to_string())?;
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
}
