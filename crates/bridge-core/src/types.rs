use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Port of `src/shared/types.ts`.
///
/// Registry event published on `bridge.registry`. `type` is one of
/// `join | leave | room-join | room-leave | who-there | here`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEvent {
    #[serde(rename = "type")]
    pub kind: RegistryEventType,
    #[serde(rename = "agentId")]
    pub agent_id: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Present on "here" responses: every room the responder is in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rooms: Vec<String>,
    /// Memorable DM handles (set via set_name) this agent also answers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RegistryEventType {
    Join,
    Leave,
    RoomJoin,
    RoomLeave,
    WhoThere,
    Here,
}

/// Roster entry folded from presence + registry events.
///
/// Port of `AgentPresence` in `src/shared/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPresence {
    pub agent_id: String,
    pub display_name: String,
    pub project: Option<String>,
    pub rooms: HashSet<String>,
    pub aliases: HashSet<String>,
    pub joined_at: i64,
    pub last_seen: i64,
}

/// One buffered message pulled from a DM / room subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxMessage {
    pub from: String,
    pub content: String,
    pub timestamp: i64,
}

impl InboxMessage {
    pub fn now(from: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            content: content.into(),
            timestamp: now_ms(),
        }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_event_serializes_like_ts() {
        let event = RegistryEvent {
            kind: RegistryEventType::RoomJoin,
            agent_id: "pi-1".into(),
            display_name: "Pi".into(),
            project: Some("proj".into()),
            room: Some("lobby".into()),
            rooms: vec![],
            aliases: vec![],
            timestamp: 42,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "room-join");
        assert_eq!(json["agentId"], "pi-1");
        assert_eq!(json["displayName"], "Pi");
        assert!(json.get("rooms").is_none(), "empty vecs are skipped");
        assert!(json.get("aliases").is_none());

        let back: RegistryEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn registry_event_round_trips_here_with_rooms() {
        let event = RegistryEvent {
            kind: RegistryEventType::Here,
            agent_id: "claude-code-1".into(),
            display_name: "Claude".into(),
            project: None,
            room: None,
            rooms: vec!["lobby".into()],
            aliases: vec!["auth-reviewer".into()],
            timestamp: 7,
        };
        let text = serde_json::to_string(&event).unwrap();
        let back: RegistryEvent = serde_json::from_str(&text).unwrap();
        assert_eq!(back, event);
    }
}
