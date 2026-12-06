//! Deprecated: the single generic worker has been replaced by managed agent
//! processes.
//!
//! Agents now run inside the `fornax-agentd` processes placed by the control
//! plane supervisor (`/agents`). This binary is kept only so older scripts
//! fail loudly instead of claiming runs without an agent identity.

fn main() -> anyhow::Result<()> {
    anyhow::bail!(
        "fornax-worker is deprecated; configure and start agents in the control plane /agents page"
    )
}
