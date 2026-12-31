//! Registers the bridge in Claude Code's config: the MCP server in
//! `~/.claude.json` and the rewake Stop hook in `~/.claude/settings.json`.
//!
//! Registrations written by the TypeScript releases (`node .../index.js`,
//! `node .../bridge-rewake.js`) are repointed at the native binaries. Anything
//! that does not look like something setup wrote is left alone.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde_json::{json, Map, Value};

const SERVER_NAME: &str = "bridge-harness";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Added,
    Updated,
    UpToDate,
    /// The user wired it up some other way; not touched.
    Custom,
}

impl Outcome {
    pub fn changed(self) -> bool {
        matches!(self, Outcome::Added | Outcome::Updated)
    }
}

/// Read a JSON object. A missing or blank file is an empty object; anything
/// unreadable is an error, because writing back would destroy the user's file.
pub fn read_json(path: &Path) -> Result<Value, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str(&text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(format!("{} is not a JSON object", path.display())),
        Err(e) => Err(format!("{} is not valid JSON: {e}", path.display())),
    }
}

/// Replace the file atomically, keeping its permissions and any symlink to it.
pub fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut tmp = target.clone().into_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        // Private from the start: ~/.claude.json can hold credentials.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            serde_json::to_writer_pretty(&mut file, value)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            if let Ok(meta) = std::fs::metadata(&target) {
                std::fs::set_permissions(&tmp, meta.permissions())?;
            }
            std::fs::rename(&tmp, &target)
        })();
        if result.is_err() {
            std::fs::remove_file(&tmp).ok();
        }
        result
    };
    write().map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn object_at<'a>(
    parent: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    parent
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("\"{key}\" is not an object"))
}

fn update_server(entry: &mut Value, mcp_path: &str) -> Outcome {
    let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
    let args: Vec<&str> = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|args| args.iter().map(|a| a.as_str().unwrap_or("")).collect())
        .unwrap_or_default();
    if command == mcp_path && args.is_empty() {
        return Outcome::UpToDate;
    }
    let ours = match file_name(command) {
        "bridge-harness-mcp" => args.is_empty(),
        "node" | "bun" => matches!(args[..], [script] if script.ends_with("mcp-server/index.js")),
        _ => false,
    };
    if !ours {
        return Outcome::Custom;
    }
    entry["command"] = json!(mcp_path);
    entry["args"] = json!([]);
    Outcome::Updated
}

/// Register the MCP server for every project (user scope). `claude mcp add`
/// defaults to the current directory only, which is what earlier releases
/// did, so those per-project entries are repointed too: they take precedence.
pub fn register_mcp(config: &mut Value, mcp_path: &str) -> Result<Outcome, String> {
    let root = config.as_object_mut().ok_or("not a JSON object")?;
    let mut local_updated = false;
    if let Some(projects) = root.get_mut("projects").and_then(Value::as_object_mut) {
        for project in projects.values_mut() {
            if let Some(entry) = project
                .get_mut("mcpServers")
                .and_then(|servers| servers.get_mut(SERVER_NAME))
            {
                local_updated |= update_server(entry, mcp_path) == Outcome::Updated;
            }
        }
    }
    let servers = object_at(root, "mcpServers")?;
    let outcome = match servers.get_mut(SERVER_NAME) {
        Some(entry) => update_server(entry, mcp_path),
        None => {
            servers.insert(
                SERVER_NAME.to_string(),
                json!({ "type": "stdio", "command": mcp_path, "args": [] }),
            );
            Outcome::Added
        }
    };
    Ok(if local_updated { Outcome::Updated } else { outcome })
}

fn shell_quote(path: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-@+".contains(c);
    if path.chars().all(safe) {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// `[node ]<path to bridge-rewake[.js]>` and nothing else.
fn is_stock_hook(command: &str) -> bool {
    let command = command.trim();
    let path = command.strip_prefix("node ").unwrap_or(command).trim();
    let quoted = ['\'', '"']
        .iter()
        .find_map(|&q| path.strip_prefix(q)?.strip_suffix(q));
    if quoted.is_none() && path.contains(char::is_whitespace) {
        return false;
    }
    matches!(
        file_name(quoted.unwrap_or(path)),
        "bridge-rewake" | "bridge-rewake.js"
    )
}

pub fn register_hook(settings: &mut Value, hook_path: &str) -> Result<Outcome, String> {
    let command = shell_quote(hook_path);
    let root = settings.as_object_mut().ok_or("not a JSON object")?;
    let stop = object_at(root, "hooks")?
        .entry("Stop")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("\"hooks.Stop\" is not an array")?;

    let mut found = None;
    for hook in stop
        .iter_mut()
        .filter_map(|group| group.get_mut("hooks")?.as_array_mut())
        .flatten()
    {
        let Some(current) = hook.get("command").and_then(Value::as_str) else {
            continue;
        };
        if !current.contains("bridge-rewake") {
            continue;
        }
        let outcome = if current == command {
            Outcome::UpToDate
        } else if is_stock_hook(current) {
            hook["command"] = json!(command);
            Outcome::Updated
        } else {
            Outcome::Custom
        };
        if found != Some(Outcome::Updated) {
            found = Some(outcome);
        }
    }
    if let Some(outcome) = found {
        return Ok(outcome);
    }

    stop.push(json!({
        "matcher": "*",
        "hooks": [{
            "type": "command",
            "command": command,
            "asyncRewake": true,
            "rewakeMessage": "Incoming message via NATS bridge. Call the `read` tool from MCP `bridge-harness` to read it and respond with `send` if appropriate.",
            "rewakeSummary": "Incoming message from bridge",
        }],
    }));
    Ok(Outcome::Added)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MCP: &str = "/opt/bin/bridge-harness-mcp";
    const HOOK: &str = "/opt/bin/bridge-rewake";
    const OLD_MCP: &str = "/usr/lib/node_modules/@cocodrino/bridge-harness/dist/mcp-server/index.js";

    #[test]
    fn mcp_migrates_user_and_project_entries_keeping_env() {
        let old = json!({ "command": "node", "args": [OLD_MCP], "env": { "BRIDGE_PROJECT": "x" } });
        let mut config = json!({
            "mcpServers": { "other": { "command": "foo" }, "bridge-harness": old },
            "projects": { "/a": { "mcpServers": { "bridge-harness": old } }, "/b": {} },
        });
        assert_eq!(register_mcp(&mut config, MCP), Ok(Outcome::Updated));
        let new = json!({ "command": MCP, "args": [], "env": { "BRIDGE_PROJECT": "x" } });
        assert_eq!(config["mcpServers"]["bridge-harness"], new);
        assert_eq!(config["projects"]["/a"]["mcpServers"]["bridge-harness"], new);
        assert_eq!(config["mcpServers"]["other"], json!({ "command": "foo" }));
        assert_eq!(register_mcp(&mut config, MCP), Ok(Outcome::UpToDate));
    }

    #[test]
    fn mcp_leaves_custom_commands_alone() {
        for entry in [
            json!({ "command": "ssh", "args": ["host", "bridge-harness-mcp"] }),
            json!({ "type": "http", "url": "http://localhost:1" }),
        ] {
            let mut config = json!({ "mcpServers": { "bridge-harness": entry } });
            let before = config.clone();
            assert_eq!(register_mcp(&mut config, MCP), Ok(Outcome::Custom));
            assert_eq!(config, before);
        }
    }

    #[test]
    fn hook_migrates_in_place_and_keeps_its_neighbours() {
        let mut settings = json!({ "model": "opus", "hooks": { "Stop": [ { "hooks": [
            { "type": "command", "command": "notify-send done" },
            { "type": "command", "command": "node /x/hooks/bridge-rewake.js", "asyncRewake": true },
        ] } ] } });
        assert_eq!(register_hook(&mut settings, HOOK), Ok(Outcome::Updated));
        let hooks = &settings["hooks"]["Stop"][0]["hooks"];
        assert_eq!(hooks[0]["command"], "notify-send done");
        assert_eq!(hooks[1], json!({ "type": "command", "command": HOOK, "asyncRewake": true }));
        assert_eq!(register_hook(&mut settings, HOOK), Ok(Outcome::UpToDate));
    }

    #[test]
    fn hook_leaves_custom_commands_alone() {
        for command in [
            "BRIDGE_AGENT_ID=me node /x/bridge-rewake.js",
            "/usr/bin/env A=1 /x/bridge-rewake",
            "node /x/bridge-rewake.js 2>/dev/null",
        ] {
            let mut settings = json!({ "hooks": { "Stop": [ { "hooks": [ { "command": command } ] } ] } });
            let before = settings.clone();
            assert_eq!(register_hook(&mut settings, HOOK), Ok(Outcome::Custom), "{command}");
            assert_eq!(settings, before);
        }
    }

    #[test]
    fn hook_path_with_spaces_is_quoted_and_recognised_again() {
        let mut settings = json!({});
        let path = "/Users/Ana M/bin/bridge-rewake";
        assert_eq!(register_hook(&mut settings, path), Ok(Outcome::Added));
        let command = &settings["hooks"]["Stop"][0]["hooks"][0]["command"];
        assert_eq!(command, "'/Users/Ana M/bin/bridge-rewake'");
        assert_eq!(register_hook(&mut settings, path), Ok(Outcome::UpToDate));
        assert_eq!(register_hook(&mut settings, HOOK), Ok(Outcome::Updated));
    }

    #[test]
    fn unexpected_shapes_are_errors() {
        assert!(register_mcp(&mut json!({ "mcpServers": [] }), MCP).is_err());
        assert!(register_hook(&mut json!({ "hooks": [] }), HOOK).is_err());
        assert!(register_hook(&mut json!({ "hooks": { "Stop": {} } }), HOOK).is_err());
    }
}
