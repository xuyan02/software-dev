//! Control protocol between the agent supervisor and one multi-agent `foundry-agentd`.
//!
//! The supervisor owns placement: it decides which agent runs in which
//! process, mints that agent's session token, and sends both over a local Unix
//! socket. Tokens never travel in `argv` or the environment.

use serde::{Deserialize, Serialize};

/// One command sent to an agentd process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AgentdCommand {
    /// Start (or replace) one agent worker.
    AddAgent {
        agent_id: String,
        token: String,
        project_id: String,
    },
    /// Ask one worker to rescan its assigned tasks now.
    WakeAgent { agent_id: String },
    /// Stop one agent worker without affecting the others.
    RemoveAgent { agent_id: String },
    /// Stop every worker and exit.
    Shutdown,
    /// Readiness/diagnostic probe.
    Ping,
}

/// The answer to one [`AgentdCommand`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentdReply {
    Ok,
    Error { message: String },
}

impl AgentdReply {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn commands_round_trip_through_json_lines() {
        let command = AgentdCommand::AddAgent {
            agent_id: "agent-1".to_owned(),
            token: "secret".to_owned(),
            project_id: "project-1".to_owned(),
        };
        let encoded = serde_json::to_string(&command).expect("encode command");
        assert_eq!(
            serde_json::from_str::<AgentdCommand>(&encoded).expect("decode command"),
            command
        );

        let reply = AgentdReply::error("boom");
        let encoded = serde_json::to_string(&reply).expect("encode reply");
        assert_eq!(
            serde_json::from_str::<AgentdReply>(&encoded).expect("decode reply"),
            reply
        );
    }

    #[test]
    fn every_command_has_a_distinct_tag() {
        let commands = [
            AgentdCommand::AddAgent {
                agent_id: "a".to_owned(),
                token: "t".to_owned(),
                project_id: "p".to_owned(),
            },
            AgentdCommand::RemoveAgent {
                agent_id: "a".to_owned(),
            },
            AgentdCommand::Shutdown,
            AgentdCommand::Ping,
        ];

        let tags = commands
            .iter()
            .map(|command| {
                serde_json::to_value(command).expect("encode command")["command"]
                    .as_str()
                    .expect("a tag")
                    .to_owned()
            })
            .collect::<HashSet<_>>();

        assert_eq!(tags.len(), commands.len());
    }
}
