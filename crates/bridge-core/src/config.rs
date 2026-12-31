use std::collections::HashMap;
use std::process::Command;
use std::sync::LazyLock;

use super::types::{now_ms, AgentPresence};

pub const NATS_URL_DEFAULT: &str = "nats://localhost:4222";

/// JetStream store used when this process auto-starts nats-server.
/// Ephemeral: agents die on reboot anyway.
pub const JETSTREAM_STORE_DIR: &str = "/tmp/bridge-harness-js";

pub const PRESENCE_INTERVAL_MS: u64 = 30_000;
pub const PRESENCE_TTL_MS: i64 = 60_000;
pub const NATS_START_TIMEOUT_MS: u64 = 5_000;
pub const NATS_RETRY_INTERVAL_MS: u64 = 200;

/// Where the NATS URL comes from: `BRIDGE_NATS_URL` or the default.
pub fn nats_url() -> String {
    std::env::var("BRIDGE_NATS_URL").unwrap_or_else(|_| NATS_URL_DEFAULT.to_string())
}

/// `true` for the broker this machine can start by itself. Any other URL
/// belongs to someone else's server, so nothing is started for it.
pub fn is_default_local_broker(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, "4222"));
    matches!(host, "localhost" | "127.0.0.1") && port == "4222"
}

fn git_toplevel() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if top.is_empty() {
        None
    } else {
        Some(top)
    }
}

fn basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// Project (git worktree) name. `BRIDGE_PROJECT` wins; otherwise the basename
/// of `git rev-parse --show-toplevel`; otherwise the cwd basename.
/// Port of `getProject()` in `src/shared/config.ts`.
pub fn get_project() -> String {
    if let Ok(project) = std::env::var("BRIDGE_PROJECT") {
        if !project.is_empty() {
            return project;
        }
    }
    if let Some(top) = git_toplevel() {
        return basename(&top);
    }
    std::env::current_dir()
        .map(|p| basename(&p.to_string_lossy()))
        .unwrap_or_else(|_| ".".to_string())
}

/// Pure variant of [`get_project`] taking the env value explicitly, for tests.
pub fn get_project_from_env(env_project: Option<&str>, git_top: Option<&str>, cwd: &str) -> String {
    if let Some(p) = env_project {
        if !p.is_empty() {
            return p.to_string();
        }
    }
    if let Some(top) = git_top {
        return basename(top);
    }
    basename(cwd)
}

/// `BRIDGE_AGENT_ID` when set, otherwise `<base>-<ppid>`. The ppid anchor is
/// deliberate: the rewake hook is a child of the same Claude Code process, so
/// both derive the same id with no coordination.
/// Port of `generateAgentId()` in `src/shared/config.ts`.
pub fn generate_agent_id(base: &str) -> String {
    if let Ok(id) = std::env::var("BRIDGE_AGENT_ID") {
        if !id.is_empty() {
            return id;
        }
    }
    format!("{base}-{}", unsafe { libc::getppid() })
}

/// `BRIDGE_AGENT_ID` override lookup, for tests that inject the env.
pub fn generate_agent_id_with(base: &str, env_id: Option<&str>, ppid: i32) -> String {
    if let Some(id) = env_id {
        if !id.is_empty() {
            return id.to_string();
        }
    }
    format!("{base}-{ppid}")
}

/// `BRIDGE_DISPLAY_NAME` when set; else `<fallback> @ <cmux surface name>` when
/// running under cmux; else the fallback. Port of `getDisplayName()` in
/// `src/shared/config.ts` (the cmux surface probe included).
pub fn get_display_name(fallback: &str) -> String {
    if let Ok(name) = std::env::var("BRIDGE_DISPLAY_NAME") {
        if !name.is_empty() {
            return name;
        }
    }
    if let Some(surface) = cmux_surface_name() {
        return format!("{fallback} @ {surface}");
    }
    fallback.to_string()
}

/// Resolve the human-readable cmux surface name, if any. Returns `None`
/// outside cmux. Cached: the probe spawns `cmux tree`, once per process.
fn cmux_surface_name() -> Option<String> {
    static CACHE: LazyLock<Option<String>> = LazyLock::new(|| {
        let surface_id = std::env::var("CMUX_SURFACE_ID").ok()?;
        let bin = std::env::var("CMUX_BUNDLED_CLI_PATH").unwrap_or_else(|_| "cmux".to_string());
        let out = Command::new(&bin)
            .args(["tree", "--all", "--json"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let tree: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
        let raw = find_here_title(&tree)?;
        if let Some(custom) = as_custom_name(&raw) {
            return Some(custom);
        }
        Some(format!("cmux:{}", surface_id[..surface_id.len().min(8)].to_lowercase()))
    });
    CACHE.clone()
}

fn find_here_title(node: &serde_json::Value) -> Option<String> {
    if let Some(obj) = node.as_object() {
        if obj.get("here").and_then(serde_json::Value::as_bool) == Some(true) {
            if let Some(title) = obj.get("title").and_then(serde_json::Value::as_str) {
                return Some(title.to_string());
            }
        }
        for value in obj.values() {
            if let Some(found) = find_here_title(value) {
                return Some(found);
            }
        }
    } else if let Some(arr) = node.as_array() {
        for value in arr {
            if let Some(found) = find_here_title(value) {
                return Some(found);
            }
        }
    }
    None
}

/// A surface title counts as a user-set custom name only if it doesn't start
/// with a status glyph/spinner and is a short slug (≤24 chars, ≤2 words).
fn as_custom_name(raw: &str) -> Option<String> {
    let first = raw.chars().next()?;
    if !first.is_alphanumeric() {
        return None;
    }
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() || clean.chars().count() > 24 || clean.split(' ').count() > 2 {
        return None;
    }
    Some(clean)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceEvent {
    pub agent: String,
    pub status: String,
    pub project: Option<String>,
}

impl PresenceEvent {
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            agent: value.get("agent")?.as_str()?.to_string(),
            status: value.get("status")?.as_str()?.to_string(),
            project: value.get("project").and_then(serde_json::Value::as_str).map(str::to_string),
        })
    }
}

/// Fold one presence heartbeat into the roster.
///
/// Presence is a global broadcast, so an agent receives its OWN heartbeats.
/// `self` must be passed so they can be dropped: otherwise the agent invents a
/// roster entry for itself whose `rooms` stays empty forever (room membership
/// only arrives via registry events). Returns `true` when the roster changed.
/// Port of `applyPresenceEvent` in `src/shared/presence.ts`.
pub fn apply_presence_event(
    roster: &mut HashMap<String, AgentPresence>,
    event: &PresenceEvent,
    self_id: &str,
    now: i64,
) -> bool {
    if event.agent == self_id {
        return false;
    }
    if event.status == "offline" {
        return roster.remove(&event.agent).is_some();
    }
    if let Some(existing) = roster.get_mut(&event.agent) {
        existing.last_seen = now;
        if let Some(project) = &event.project {
            existing.project = Some(project.clone());
        }
        return true;
    }
    roster.insert(
        event.agent.clone(),
        AgentPresence {
            agent_id: event.agent.clone(),
            display_name: event.agent.clone(),
            project: event.project.clone(),
            rooms: Default::default(),
            aliases: Default::default(),
            joined_at: now,
            last_seen: now,
        },
    );
    true
}

pub fn now() -> i64 {
    now_ms()
}

/// `true` when a `nats-server` binary is on PATH. Port of
/// `detectNatsInstalled()` in `src/nats-manager/index.ts`.
pub fn detect_nats_installed() -> bool {
    which("nats-server").is_some()
}

pub fn which(bin: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Install instructions for the current platform. Port of
/// `getNatsInstallInstructions()`.
pub fn get_nats_install_instructions() -> String {
    if std::env::consts::FAMILY == "unix" && cfg!(target_os = "macos") {
        "brew install nats-server".to_string()
    } else {
        "# Option 1 (Go):\n  go install github.com/nats-io/nats-server/v2@latest\n# Option 2 (direct download):\n  https://github.com/nats-io/nats-server/releases/latest".to_string()
    }
}

/// `true` when something accepts TCP on the given port. Port of
/// `checkNatsRunning()` (host `localhost`, default port 4222).
pub async fn check_nats_running(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

pub fn check_nats_running_sync(port: u16) -> bool {
    use std::net::TcpStream;
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

/// Spawn `nats-server -js -a 127.0.0.1 --store_dir /tmp/bridge-harness-js`,
/// detached from this process group so it outlives whichever agent started
/// it. The broker is shared by every agent on the machine, so it is
/// deliberately never killed by this process. Port of `startNatsServer()`.
///
/// Loopback only, unlike the TS original: the broker has no authentication
/// and messages reach agents as prompts.
pub fn start_nats_server() -> std::io::Result<()> {
    std::fs::create_dir_all(JETSTREAM_STORE_DIR)?;
    let mut command = std::process::Command::new("nats-server");
    command
        .args(["-js", "-a", "127.0.0.1", "--store_dir", JETSTREAM_STORE_DIR])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Detach: new session, so SIGHUP / parent exit cannot take the broker down.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Drop the handle: dropping a Child does not kill the process. The child
    // (own session via setsid) reparents to init and keeps running as the
    // shared broker; we never wait/kill it.
    let _child = command.spawn()?;
    Ok(())
}

pub async fn wait_for_nats(port: u16, timeout_ms: u64, retry_ms: u64) -> std::io::Result<()> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while tokio::time::Instant::now() < deadline {
        if check_nats_running(port).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(retry_ms)).await;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("NATS server did not become ready within {timeout_ms}ms on port {port}"),
    ))
}

/// Probe first; if nothing is listening, start the server and wait.
/// Port of `ensureNats()`.
pub async fn ensure_nats(port: u16) -> std::io::Result<()> {
    if check_nats_running(port).await {
        return Ok(());
    }
    start_nats_server()?;
    wait_for_nats(port, NATS_START_TIMEOUT_MS, NATS_RETRY_INTERVAL_MS).await
}

/// The reconnect policy shared by every long-lived client: retry forever.
/// Port of `NATS_CONNECT_OPTIONS` in `src/shared/config.ts`.
pub fn nats_connect_options() -> async_nats::ConnectOptions {
    let options = async_nats::ConnectOptions::new()
        .max_reconnects(None)
        // Also called before the very first attempt, which must not wait.
        .reconnect_delay_callback(|attempt| {
            std::time::Duration::from_millis(if attempt <= 1 { 0 } else { 2_000 })
        });
    // async-nats parses credentials in the URL but does not log in with them.
    let Ok(server) = nats_url().parse::<async_nats::ServerAddr>() else {
        return options;
    };
    let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    match server.username() {
        Some(user) => options
            .user_and_password(decode(user), decode(server.password().unwrap_or_default())),
        None => options,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_default_local_broker_is_auto_started() {
        for url in ["nats://localhost:4222", "nats://127.0.0.1:4222", "localhost:4222", "nats://localhost"] {
            assert!(is_default_local_broker(url), "{url}");
        }
        for url in [
            "nats://localhost:4333",
            "nats://192.168.1.10:4222",
            "tls://user:pass@broker.example:4222",
            "nats://localhost.example.com:4222",
        ] {
            assert!(!is_default_local_broker(url), "{url}");
        }
    }

    #[test]
    fn get_project_prefers_env() {
        assert_eq!(get_project_from_env(Some("venflowapp"), None, "/x/y"), "venflowapp");
        assert_eq!(get_project_from_env(Some(""), Some("/home/yo/proj"), "/x/y"), "proj");
        assert_eq!(get_project_from_env(None, Some("/home/yo/proj"), "/x/y"), "proj");
        assert_eq!(get_project_from_env(None, None, "/home/yo/proj"), "proj");
    }

    #[test]
    fn generate_agent_id_uses_ppid_anchor() {
        assert_eq!(generate_agent_id_with("claude-code", None, 4242), "claude-code-4242");
        assert_eq!(generate_agent_id_with("pi", Some("my-fixed-pi"), 1), "my-fixed-pi");
        assert_eq!(generate_agent_id_with("pi", Some(""), 99), "pi-99");
    }

    #[test]
    fn as_custom_name_accepts_short_slugs_only() {
        assert_eq!(as_custom_name("auth-reviewer").as_deref(), Some("auth-reviewer"));
        // Leading whitespace fails the glyph check first, exactly like the TS
        // `/^[^\p{L}\p{N}]/u` test — the trim/collapse only applies after.
        assert_eq!(as_custom_name("  My  Agent "), None);
        assert_eq!(as_custom_name("My   Agent").as_deref(), Some("My Agent"));
        assert_eq!(as_custom_name("⠋ Working"), None);
        assert_eq!(as_custom_name("this name is way too long"), None);
        assert_eq!(as_custom_name(""), None);
    }
}
