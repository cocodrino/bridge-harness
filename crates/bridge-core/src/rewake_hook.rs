//! Claude Code rewake-hook detection.
//!
//! Port of `src/shared/rewake-hook.ts`. Claude Code has no push transport of
//! its own: the MCP server can only hand over messages when the model calls
//! `read`. What actually wakes an idle session is the `bridge-rewake` Stop
//! hook. Without it the bridge still connects and receives — messages pile
//! up in the in-memory inbox and nobody ever looks. The failure is silent,
//! so the MCP server detects the gap at startup and says so out loud.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewakeStatus {
    pub installed: bool,
    pub warning: String,
}

/// `true` when a Stop hook whose command mentions `bridge-rewake` is
/// configured. Pure and settings-object based, so it is testable without
/// touching the real home directory.
pub fn has_rewake_hook(settings: &Value) -> bool {
    let Some(stop) = settings.get("hooks").and_then(|h| h.get("Stop")).and_then(Value::as_array)
    else {
        return false;
    };
    stop.iter().any(|group| {
        group
            .get("hooks")
            .and_then(Value::as_array)
            .is_some_and(|hooks| {
                hooks.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|cmd| cmd.contains("bridge-rewake"))
                })
            })
    })
}

/// Reads `~/.claude/settings.json`, returning `None` when absent or
/// unparseable.
pub fn read_claude_settings() -> Option<Value> {
    let path = claude_settings_path();
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn claude_settings_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    home.join(".claude").join("settings.json")
}

/// Whether THIS process can be woken by an incoming message. Only meaningful
/// for the Claude Code side; under any other host (Pi, a bare binary, a
/// test) the Stop hook is irrelevant — Pi pushes natively — so we report
/// `None` rather than a misleading `false`. Port of `rewakeStatus()`.
pub fn rewake_status() -> Option<RewakeStatus> {
    let settings = read_claude_settings()?;
    if has_rewake_hook(&settings) {
        return Some(RewakeStatus {
            installed: true,
            warning: String::new(),
        });
    }
    Some(RewakeStatus {
        installed: false,
        warning: "The bridge-rewake Stop hook is NOT installed in ~/.claude/settings.json. Messages will \
            arrive but will never wake this session — you will only see them if you call `read` \
            yourself. Fix: bridge-harness-setup"
            .to_string(),
    })
}

pub fn rewake_status_for(settings: Option<&Value>) -> Option<RewakeStatus> {
    let settings = settings?;
    if has_rewake_hook(settings) {
        Some(RewakeStatus {
            installed: true,
            warning: String::new(),
        })
    } else {
        Some(RewakeStatus {
            installed: false,
            warning: "The bridge-rewake Stop hook is NOT installed in ~/.claude/settings.json. Messages will \
                arrive but will never wake this session — you will only see them if you call `read` \
                yourself. Fix: bridge-harness-setup"
                .to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_with(command: &str) -> Value {
        serde_json::json!({
            "hooks": { "Stop": [ { "hooks": [ { "command": command } ] } ] }
        })
    }

    #[test]
    fn detects_hook_by_command_substring() {
        assert!(has_rewake_hook(&settings_with("/usr/local/bin/bridge-rewake")));
        assert!(has_rewake_hook(&settings_with("node /home/x/hooks/bridge-rewake.js")));
        assert!(!has_rewake_hook(&settings_with("echo hi")));
        assert!(!has_rewake_hook(&serde_json::json!({})));
        assert!(!has_rewake_hook(&serde_json::json!({ "hooks": { "Stop": [] } })));
    }

    #[test]
    fn rewake_status_reports_missing_hook() {
        let status = rewake_status_for(Some(&serde_json::json!({}))).unwrap();
        assert!(!status.installed);
        assert!(status.warning.contains("NOT installed"));
    }

    #[test]
    fn rewake_status_reports_installed_hook() {
        let status = rewake_status_for(Some(&settings_with("bridge-rewake"))).unwrap();
        assert!(status.installed);
        assert_eq!(status.warning, "");
    }

    #[test]
    fn rewake_status_is_none_when_settings_absent() {
        assert!(rewake_status_for(None).is_none());
    }
}
