//! `bridge-harness-mcp` — MCP server (stdio, JSON-RPC) for Claude Code.
//! Port of `src/mcp-server/index.ts`. Hand-rolled JSON-RPC: no MCP SDK exists
//! for Rust with the same ergonomics, and the surface is small (9 tools).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_nats::Client;
use bridge_core::config::{
    ensure_nats, generate_agent_id, get_display_name, get_project, is_default_local_broker, nats_url,
    PresenceEvent, PRESENCE_INTERVAL_MS, PRESENCE_TTL_MS,
};
use bridge_core::config::apply_presence_event;
use bridge_core::jetstream_config::ensure_dm_stream;
use bridge_core::nats_client::{connect, decode_json, publish_json};
use bridge_core::rewake_hook::rewake_status;
use bridge_core::spawn::{build_agent_command, spawn_agent_tab_default, AgentTool, SpawnRequest};
use bridge_core::subjects::subjects;
use bridge_core::types::{now_ms, AgentPresence, InboxMessage, RegistryEvent, RegistryEventType};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinHandle;

struct State {
    inbox: Vec<InboxMessage>,
    roster: HashMap<String, AgentPresence>,
    /// Rooms this agent is subscribed to (the TS `activeSubscriptions`).
    active_rooms: HashSet<String>,
    /// set_name aliases this agent also answers to.
    dm_aliases: HashSet<String>,
    project: String,
    display_name: String,
    agent_id: String,
    sub_tasks: Vec<JoinHandle<()>>,
}

impl State {
    fn new(agent_id: String, display_name: String, project: String) -> Self {
        Self {
            inbox: Vec::new(),
            roster: HashMap::new(),
            active_rooms: HashSet::new(),
            dm_aliases: HashSet::new(),
            project,
            display_name,
            agent_id,
            sub_tasks: Vec::new(),
        }
    }
}

struct Bridge {
    client: Client,
    state: Arc<Mutex<State>>,
}

impl Bridge {
    fn new(client: Client, agent_id: String, display_name: String, project: String) -> Self {
        Self {
            client,
            state: Arc::new(Mutex::new(State::new(agent_id, display_name, project))),
        }
    }

    fn publish_registry(
        &self,
        kind: RegistryEventType,
        room: Option<&str>,
        rooms: Option<Vec<String>>,
    ) {
        let (agent_id, display_name, project, aliases) = {
            let s = self.state.lock().unwrap();
            (
                s.agent_id.clone(),
                s.display_name.clone(),
                s.project.clone(),
                s.dm_aliases.iter().cloned().collect::<Vec<_>>(),
            )
        };
        let event = RegistryEvent {
            kind,
            agent_id,
            display_name,
            project: Some(project),
            room: room.map(str::to_string),
            rooms: rooms.unwrap_or_default(),
            aliases,
            timestamp: now_ms(),
        };
        let payload = serde_json::to_value(&event).unwrap_or(Value::Null);
        let _ = publish_json_blocking(&self.client, subjects().registry().to_string(), payload);
    }

    fn publish_presence(&self) {
        let (agent_id, project) = {
            let s = self.state.lock().unwrap();
            (s.agent_id.clone(), s.project.clone())
        };
        let _ = publish_json_blocking(
            &self.client,
            subjects().presence().to_string(),
            json!({ "agent": agent_id, "status": "active", "project": project }),
        );
    }

    fn apply_registry_event(&self, value: &Value) {
        let Ok(event) = serde_json::from_value::<RegistryEvent>(value.clone()) else {
            return;
        };
        let agent_id = self.state.lock().unwrap().agent_id.clone();
        if event.agent_id == agent_id {
            return;
        }
        match event.kind {
            RegistryEventType::WhoThere => {
                let rooms: Vec<String> = self.state.lock().unwrap().active_rooms.iter().cloned().collect();
                self.publish_registry(RegistryEventType::Here, None, Some(rooms));
            }
            RegistryEventType::Here => {
                let mut s = self.state.lock().unwrap();
                let joined_at = s.roster.get(&event.agent_id).map(|p| p.joined_at).unwrap_or(event.timestamp);
                s.roster.insert(
                    event.agent_id.clone(),
                    AgentPresence {
                        agent_id: event.agent_id.clone(),
                        display_name: event.display_name.clone(),
                        project: event.project.clone(),
                        rooms: event.rooms.iter().cloned().collect(),
                        aliases: event.aliases.iter().cloned().collect(),
                        joined_at,
                        last_seen: event.timestamp,
                    },
                );
            }
            RegistryEventType::Join => {
                let mut s = self.state.lock().unwrap();
                let (existing_rooms, joined_at) = s
                    .roster
                    .get(&event.agent_id)
                    .map(|p| (Some(p.rooms.clone()), p.joined_at))
                    .unwrap_or((None, event.timestamp));
                s.roster.insert(
                    event.agent_id.clone(),
                    AgentPresence {
                        agent_id: event.agent_id.clone(),
                        display_name: event.display_name.clone(),
                        project: event.project.clone(),
                        rooms: existing_rooms.unwrap_or_default(),
                        aliases: event.aliases.iter().cloned().collect(),
                        joined_at,
                        last_seen: event.timestamp,
                    },
                );
            }
            RegistryEventType::Leave => {
                self.state.lock().unwrap().roster.remove(&event.agent_id);
            }
            RegistryEventType::RoomJoin => {
                if let Some(room) = &event.room {
                    if let Some(agent) = self.state.lock().unwrap().roster.get_mut(&event.agent_id) {
                        agent.rooms.insert(room.clone());
                    }
                }
            }
            RegistryEventType::RoomLeave => {
                if let Some(room) = &event.room {
                    if let Some(agent) = self.state.lock().unwrap().roster.get_mut(&event.agent_id) {
                        agent.rooms.remove(room);
                    }
                }
            }
        }
    }

    fn resolve_presence(&self, target: &str) -> Option<AgentPresence> {
        let s = self.state.lock().unwrap();
        if let Some(p) = s.roster.get(target) {
            return Some(p.clone());
        }
        s.roster.values().find(|a| a.aliases.contains(target)).cloned()
    }

    fn spawn_sub<F>(&self, subject: String, handler: F)
    where
        F: Fn(&Bridge, Value) + Send + Sync + 'static,
    {
        let client = self.client.clone();
        let bridge = Bridge {
            client,
            state: Arc::clone(&self.state),
        };
        let handle = tokio::spawn(async move {
            let mut sub = match bridge.client.subscribe(subject).await {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[bridge-harness] subscribe failed: {e}");
                    return;
                }
            };
            while let Some(msg) = sub.next().await {
                if let Some(value) = decode_json(&msg.payload) {
                    handler(&bridge, value);
                }
            }
        });
        self.state.lock().unwrap().sub_tasks.push(handle);
    }

    async fn setup_listeners(&self) {
        let agent_id = self.state.lock().unwrap().agent_id.clone();

        // Presence (global — legacy + lastSeen updates).
        let presence_self = agent_id.clone();
        self.spawn_sub(subjects().presence().to_string(), move |bridge, value| {
            if let Some(event) = PresenceEvent::from_json(&value) {
                let mut s = bridge.state.lock().unwrap();
                apply_presence_event(&mut s.roster, &event, &presence_self, now_ms());
            }
        });

        // Registry (global — identity events).
        self.spawn_sub(subjects().registry().to_string(), |bridge, value| {
            bridge.apply_registry_event(&value);
        });

        // Own DM inbox (global — reachable by agentId across any project).
        // Also listen on legacy "claude-code" for backward compat.
        for dm_agent in [agent_id.clone(), "claude-code".to_string()] {
            let subject = subjects().dm(&dm_agent);
            self.spawn_sub(subject, |bridge, value| {
                if let (Some(from), Some(content)) = (
                    value.get("from").and_then(Value::as_str),
                    value.get("content").and_then(Value::as_str),
                ) {
                    bridge
                        .state
                        .lock()
                        .unwrap()
                        .inbox
                        .push(InboxMessage::now(from, content));
                }
            });
        }
    }

    async fn subscribe_to_room(&self, room: String) {
        {
            let mut s = self.state.lock().unwrap();
            if !s.active_rooms.insert(room.clone()) {
                return;
            }
        }
        let project = self.state.lock().unwrap().project.clone();
        let subject = subjects().room(&project, &room);
        self.spawn_sub(subject, |bridge, value| {
            if let (Some(from), Some(content)) = (
                value.get("from").and_then(Value::as_str),
                value.get("content").and_then(Value::as_str),
            ) {
                bridge
                    .state
                    .lock()
                    .unwrap()
                    .inbox
                    .push(InboxMessage::now(from, content));
            }
        });
        self.publish_registry(RegistryEventType::RoomJoin, Some(&room), None);
        // Refresh roster for this room: ask who else is around.
        self.publish_registry(RegistryEventType::WhoThere, None, None);
    }

    fn subscribe_dm_alias(&self, name: String) {
        let subject = subjects().dm(&name);
        self.spawn_sub(subject, |bridge, value| {
            if let (Some(from), Some(content)) = (
                value.get("from").and_then(Value::as_str),
                value.get("content").and_then(Value::as_str),
            ) {
                bridge
                    .state
                    .lock()
                    .unwrap()
                    .inbox
                    .push(InboxMessage::now(from, content));
            }
        });
    }

    async fn switch_bridge(&self, new_project: &str) -> String {
        let target = new_project.trim();
        let (current, agent_id) = {
            let s = self.state.lock().unwrap();
            (s.project.clone(), s.agent_id.clone())
        };
        if target.is_empty() {
            return format!("Bridge name cannot be empty (still on \"{current}\")");
        }
        if target == current {
            return format!("Already on bridge \"{current}\"");
        }
        self.publish_registry(RegistryEventType::Leave, None, None);

        // Tear down subscriptions. Global subs get re-created with identical
        // subjects; only the room subscriptions actually change.
        {
            let mut s = self.state.lock().unwrap();
            for handle in s.sub_tasks.drain(..) {
                handle.abort();
            }
            s.active_rooms.clear();
            s.project = target.to_string();
        }

        self.setup_listeners().await;
        self.publish_presence();
        self.publish_registry(RegistryEventType::Join, None, None);
        self.subscribe_to_room(target.to_string()).await;
        // Re-subscribe any name aliases (their subs were torn down above).
        let aliases: Vec<String> = self.state.lock().unwrap().dm_aliases.iter().cloned().collect();
        for name in aliases {
            self.subscribe_dm_alias(name);
        }
        let _ = agent_id;
        format!(
            "Switched to project \"{target}\" (from \"{current}\") for rooms. Note: DMs already reach any agent by ID across projects — use_bridge is only needed to share a room."
        )
    }

    fn announce_identity(&self) {
        self.publish_presence();
        self.publish_registry(RegistryEventType::Join, None, None);
        let rooms: Vec<String> = self.state.lock().unwrap().active_rooms.iter().cloned().collect();
        for room in rooms {
            self.publish_registry(RegistryEventType::RoomJoin, Some(&room), None);
        }
        self.publish_registry(RegistryEventType::WhoThere, None, None);
    }

    async fn tool_whoami(&self) -> Value {
        let (agent_id, display_name, project, rooms, aliases) = {
            let s = self.state.lock().unwrap();
            (
                s.agent_id.clone(),
                s.display_name.clone(),
                s.project.clone(),
                s.active_rooms.iter().cloned().collect::<Vec<_>>(),
                s.dm_aliases.iter().cloned().collect::<Vec<_>>(),
            )
        };
        let rewake = rewake_status();
        json!({
            "agentId": agent_id,
            "displayName": display_name,
            "project": project,
            "rooms": rooms,
            "aliases": aliases,
            "canBeWokenByIncomingMessages": rewake.as_ref().map(|r| r.installed).unwrap_or(true),
            "rewakeWarning": rewake.as_ref().map(|r| r.warning.clone()).filter(|w| !w.is_empty()),
            "worktreeHint": format!(
                "Rooms are scoped to \"{project}\" (the git worktree captured at launch). If your current working directory is a DIFFERENT worktree, run `basename \"$(git rev-parse --show-toplevel)\"` — if it differs from \"{project}\", call use_bridge with that name to move your rooms there. DMs by agentId work regardless."
            ),
        })
    }

    /// The error to return while the broker is unreachable. The roster is only
    /// a local cache, so without this an outage reads as "nobody is online".
    fn disconnected(&self) -> Option<Value> {
        let connected = matches!(
            self.client.connection_state(),
            async_nats::connection::State::Connected
        );
        (!connected).then(|| {
            json!({
                "connected": false,
                "error": "Not connected to NATS. The bridge is down, so who is online is unknown; it reconnects automatically. Try again later.",
            })
        })
    }

    async fn tool_send(&self, args: &Value) -> Value {
        if let Some(mut error) = self.disconnected() {
            error["ok"] = json!(false);
            return error;
        }
        let to = args.get("to").and_then(Value::as_str).unwrap_or("");
        let message = args.get("message").and_then(Value::as_str).unwrap_or("");
        let (kind, target) = match to.split_once(':') {
            Some((k, t)) => (k, t),
            None => ("agent", to),
        };
        // Resolve a set_name alias to the recipient's real agentId BEFORE
        // publishing: a DM to bridge.dm.<alias> reaches the peer's inbox but
        // never wakes them — the rewake hook only watches bridge.dm.<agentId>.
        let recipient = if kind == "room" { None } else { self.resolve_presence(target) };
        let dm_target = recipient.as_ref().map_or(target, |p| p.agent_id.as_str());
        let project = self.state.lock().unwrap().project.clone();
        let subject = if kind == "room" {
            subjects().room(&project, target)
        } else {
            subjects().dm(dm_target)
        };
        let agent_id = self.state.lock().unwrap().agent_id.clone();
        let payload = json!({ "from": agent_id, "content": message, "timestamp": now_ms() });
        if let Err(error) = publish_json(&self.client, subject, payload).await {
            return json!({ "ok": false, "error": error });
        }
        // `ok` only means published: NATS accepts messages nobody receives.
        let mut result = json!({ "ok": true, "sent": to, "from": agent_id });
        if kind != "room" {
            let visible = recipient.is_some_and(|p| now_ms() - p.last_seen < PRESENCE_TTL_MS);
            result["recipientVisible"] = json!(visible);
            if !visible {
                result["warning"] = json!(format!(
                    "\"{target}\" is not visible on the bridge, so assume it will not get this message: DMs are not kept for agents that are offline. Check the agentId with list_agents and resend."
                ));
            }
        }
        result
    }

    async fn tool_list_agents(&self) -> Value {
        if let Some(error) = self.disconnected() {
            return error;
        }
        let now = now_ms();
        let s = self.state.lock().unwrap();
        let agents: Vec<Value> = s
            .roster
            .values()
            .filter(|a| now - a.last_seen < PRESENCE_TTL_MS)
            .map(|a| {
                json!({
                    "agentId": a.agent_id,
                    "displayName": a.display_name,
                    "project": a.project,
                    "rooms": a.rooms.iter().collect::<Vec<_>>(),
                    "aliases": a.aliases.iter().collect::<Vec<_>>(),
                    "lastSeen": a.last_seen,
                })
            })
            .collect();
        json!({ "connected": true, "self": s.agent_id, "agents": agents })
    }

    async fn tool_who_is_in(&self, room: &str) -> Value {
        if let Some(error) = self.disconnected() {
            return error;
        }
        let now = now_ms();
        let s = self.state.lock().unwrap();
        s.roster
            .values()
            .filter(|a| now - a.last_seen < PRESENCE_TTL_MS && a.rooms.contains(room))
            .map(|a| {
                json!({
                    "agentId": a.agent_id,
                    "displayName": a.display_name,
                    "project": a.project,
                    "lastSeen": a.last_seen,
                })
            })
            .collect::<Vec<_>>()
            .into()
    }
}

fn text_result(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn json_text_result(value: Value) -> Value {
    text_result(serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string()))
}

fn tools_list() -> Value {
    let tool = |name: &str, description: &str, input_schema: Value| {
        json!({ "name": name, "description": description, "inputSchema": input_schema })
    };
    let empty = json!({ "type": "object", "properties": {} });
    json!({ "tools": [
        tool("whoami", "Get your own identity on the bridge: agentId (how others DM you), displayName, project (your git worktree — scopes your rooms only), and the rooms you're in. Other agents can DM you by your agentId from any project. NOTE: `project` was captured when this agent started and does NOT follow you if you cd into a different git worktree — verify it still matches your working directory (see the hint in the output) and use `use_bridge` to realign your rooms if it drifted. DMs are unaffected.", empty.clone()),
        tool("set_name", "Give this agent a memorable name so others can reach it reliably. Sets your displayName (shown in list_agents) AND registers the name as a DM alias, so other agents can `send` to `agent:<name>` — a stable, human-friendly handle that doesn't change. Use it when the user tells you what to be called, e.g. set_name \"auth-reviewer\". Pick a unique name; two agents sharing a name would both receive its DMs.", json!({ "type": "object", "properties": { "name": { "type": "string", "description": "Your memorable handle, e.g. \"auth-reviewer\" (kebab-case recommended)" } }, "required": ["name"] })),
        tool("use_bridge", "Join another project's ROOM space at runtime (no restart). Two uses: (1) realign your rooms after you moved to a different git worktree than the one captured at launch — pass `basename $(git rev-parse --show-toplevel)`; (2) share an isolated room with agents in another project (both call use_bridge with the same name). You usually DON'T need this just to message someone — DMs and list_agents already work across projects by identity.", json!({ "type": "object", "properties": { "bridge": { "type": "string", "description": "The project/room-space name to join — usually the basename of your current git worktree, or the other agent's project" } }, "required": ["bridge"] })),
        tool("who_is_in", "List agents present in a specific room. Rooms are scoped to YOUR project, so this reflects your project's room only. To reach an agent in another project, DM it by agentId (list_agents shows everyone) instead of relying on a shared room.", json!({ "type": "object", "properties": { "room": { "type": "string" } }, "required": ["room"] })),
        tool("join_room", "Join a room in YOUR project to receive its messages. Rooms are project-scoped, so joining only connects you with agents in the same project — it does NOT bridge to another worktree. To reach an agent elsewhere, DM it by agentId (see list_agents). You auto-join your project's default lobby on connect, so you rarely need this.", json!({ "type": "object", "properties": { "room": { "type": "string", "description": "Room name within your own project" } }, "required": ["room"] })),
        tool("send", "Send a message to an agent or a room. DMs (agent:<id>) are GLOBAL — they reach the recipient by identity across any project/worktree, so prefer a DM to reach a specific agent. Rooms (room:<name>) are scoped to YOUR project, so a room only reaches agents in the same project. Use list_agents to get exact agent IDs.", json!({ "type": "object", "properties": { "to": { "type": "string", "description": "\"agent:pi-a3f7\" (global DM, preferred) or \"room:venflowapp\" (your project only)" }, "message": { "type": "string" } }, "required": ["to", "message"] })),
        tool("read", "Read pending messages from the inbox", empty.clone()),
        tool("list_agents", "List the OTHER active agents on the bridge (seen in the last 60s), across ALL projects/worktrees. `connected: true` with empty `agents` means you are alone; `connected: false` means the bridge is down and who is online is unknown. Each entry includes its `project` so you know where it is; you can DM any of them by `agent:<agentId>` regardless of project.", empty.clone()),
        tool("spawn_agent", "Spawn a NEW agent (pi or claude) in a fresh terminal tab/pane and have it auto-register on the bridge, then report back to YOU. Use it when the user says e.g. \"crea un agente de pi para que verifique X\". It detects the terminal host (cmux, tmux, zellij) and opens the tab programmatically; if the host can't (a plain emulator), it returns the exact command for the user to run. The new agent is told to set_name to `name`, DM you to confirm it's active, then do `task` — so after calling this, wait for its confirmation DM (use `read`).", json!({ "type": "object", "properties": { "tool": { "type": "string", "enum": ["pi", "claude"], "description": "Which agent CLI to launch: \"pi\" or \"claude\"" }, "name": { "type": "string", "description": "Memorable handle the new agent will claim (e.g. \"test-verifier\"); how you'll address it on the bridge" }, "task": { "type": "string", "description": "What the new agent should do, in plain language" } }, "required": ["tool", "name", "task"] })),
    ]})
}

async fn handle_tools_call(bridge: &Bridge, args: &Value) -> Value {
    let name = args.get("name").and_then(Value::as_str).unwrap_or("");
    let params = args.get("arguments").cloned().unwrap_or(Value::Null);
    match name {
        "whoami" => json_text_result(bridge.tool_whoami().await),
        "set_name" => {
            let n = params.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if n.is_empty() {
                return text_result("Name cannot be empty.".to_string());
            }
            let (agent_id, newly_added) = {
                let mut s = bridge.state.lock().unwrap();
                s.display_name = n.clone();
                (s.agent_id.clone(), s.dm_aliases.insert(n.clone()))
            };
            if newly_added {
                bridge.subscribe_dm_alias(n.clone());
            }
            bridge.publish_registry(RegistryEventType::Join, None, None);
            text_result(format!(
                "Name set to \"{n}\". Others can now DM you as agent:{n}, and list_agents shows you as \"{n}\". Your original agentId ({agent_id}) still works too."
            ))
        }
        "use_bridge" => {
            let target = params.get("bridge").and_then(Value::as_str).unwrap_or("");
            text_result(bridge.switch_bridge(target).await)
        }
        "who_is_in" => {
            let room = params.get("room").and_then(Value::as_str).unwrap_or("");
            json_text_result(bridge.tool_who_is_in(room).await)
        }
        "join_room" => {
            let room = params.get("room").and_then(Value::as_str).unwrap_or("").to_string();
            let project = bridge.state.lock().unwrap().project.clone();
            bridge.subscribe_to_room(room.clone()).await;
            text_result(format!(
                "Joined room \"{room}\" in project \"{project}\". (Rooms are project-scoped; DM by agentId to reach other projects.)"
            ))
        }
        "send" => json_text_result(bridge.tool_send(&params).await),
        "read" => {
            let messages = std::mem::take(&mut bridge.state.lock().unwrap().inbox);
            let value: Value = messages
                .iter()
                .map(|m| json!({ "from": m.from, "content": m.content, "timestamp": m.timestamp }))
                .collect::<Vec<_>>()
                .into();
            json_text_result(value)
        }
        "list_agents" => json_text_result(bridge.tool_list_agents().await),
        "spawn_agent" => {
            let tool = match params.get("tool").and_then(Value::as_str) {
                Some("pi") => AgentTool::Pi,
                Some("claude") => AgentTool::Claude,
                _ => return text_result("tool must be \"pi\" or \"claude\"".to_string()),
            };
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let task = params.get("task").and_then(Value::as_str).unwrap_or("").to_string();
            let (requester, requester_display) = {
                let s = bridge.state.lock().unwrap();
                (s.agent_id.clone(), s.display_name.clone())
            };
            let req = SpawnRequest {
                tool,
                name: name.clone(),
                task,
                requester: requester.clone(),
                requester_display: Some(requester_display),
            };
            let cmd = build_agent_command(&req);
            let result = spawn_agent_tab_default(&cmd);
            if result.spawned {
                text_result(format!(
                    "✅ Spawned {} agent \"{name}\" — {}. It will set_name \"{name}\" and DM you ({requester}) when it's active. Call `read` to catch its confirmation.",
                    tool.as_str(),
                    result.detail
                ))
            } else {
                text_result(format!(
                    "⚠️ Could not open a tab here ({}). Run this in a new tab yourself — it launches \"{name}\" and it will DM you ({requester}) once active:\n\n{}",
                    result.detail,
                    result.manual_command.unwrap_or_default()
                ))
            }
        }
        other => text_result(format!("Unknown tool: {other}")),
    }
}

fn publish_json_blocking(client: &Client, subject: String, value: Value) -> std::io::Result<()> {
    // Fire-and-forget publish from sync helpers: the underlying client
    // queues the message; flush errors are non-fatal (TS `nc.publish`
    // likewise does not await).
    let client = client.clone();
    tokio::task::spawn(async move {
        let _ = publish_json(&client, subject, value).await;
    });
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Parent-death watchdog: if Claude Code exits without signaling us
    // (crash or force kill), this process is reparented to init (ppid
    // becomes 1). Detect that and exit cleanly so we don't linger as a
    // zombie agent on the bridge.
    let initial_ppid = unsafe { libc::getppid() };
    if initial_ppid != 1 {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let ppid = unsafe { libc::getppid() };
                if ppid == 1 || ppid != initial_ppid {
                    std::process::exit(0);
                }
            }
        });
    }

    // Graceful shutdown on SIGTERM/SIGINT: publish `leave`, drain, exit.
    tokio::spawn(async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
            let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        std::process::exit(0);
    });

    if is_default_local_broker(&nats_url()) {
        ensure_nats(4222).await?;
    }
    let client = connect().await.map_err(|e| format!("connect: {e}"))?;
    let bridge = Arc::new(Bridge::new(
        client,
        generate_agent_id("claude-code"),
        get_display_name("Claude Code"),
        get_project(),
    ));

    // Re-announce identity after every reconnect: while we were away, other
    // agents aged us out of their rosters and their own join/here events
    // were not retained.
    {
        let bridge = Arc::clone(&bridge);
        tokio::spawn(async move {
            let client = bridge.client.clone();
            bridge_core::nats_client::watch_reconnects(&client, move || {
                eprintln!("[bridge-harness] Reconnected to NATS — re-announcing identity.");
                bridge.announce_identity();
            })
            .await;
        });
    }

    // Provision the durable DM stream (idempotent). If JetStream is disabled
    // on the server, warn and continue — live delivery over core NATS still
    // works, only redelivery is lost.
    if let Err(err) = ensure_dm_stream(&bridge.client).await {
        eprintln!(
            "[bridge-harness] JetStream unavailable — DM durability disabled. Run nats-server with -js for reliable wakes. Details: {err}"
        );
    }

    // Loud startup check: connecting successfully says nothing about whether
    // this session can actually be woken.
    if let Some(status) = rewake_status() {
        if !status.installed {
            eprintln!("[bridge-harness] {}", status.warning);
        }
    }

    bridge.setup_listeners().await;
    bridge.publish_presence();
    bridge.publish_registry(RegistryEventType::Join, None, None);
    // Join the project room (shared lobby) by default.
    let project = bridge.state.lock().unwrap().project.clone();
    bridge.subscribe_to_room(project).await;

    // Heartbeat.
    {
        let bridge = Arc::clone(&bridge);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(PRESENCE_INTERVAL_MS)).await;
                bridge.publish_presence();
            }
        });
    }

    // MCP over stdio: newline-delimited JSON-RPC. stdout is the protocol
    // channel; everything else goes to stderr.
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let stdout = tokio::io::stdout();
    let mut out = tokio::io::BufWriter::new(stdout);

    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        let params = request.get("params").cloned().unwrap_or(Value::Null);

        let response = match method {
            "initialize" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2024-11-05"),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "bridge-harness", "version": env!("CARGO_PKG_VERSION") },
                }
            })),
            "notifications/initialized" | "notifications/cancelled" => None,
            "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
            "tools/list" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": tools_list() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": handle_tools_call(&bridge, &json!({ "name": name, "arguments": arguments })).await,
                }))
            }
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") },
            })),
        };
        if let Some(response) = response {
            out.write_all(serde_json::to_string(&response)?.as_bytes()).await?;
            out.write_all(b"\n").await?;
            out.flush().await?;
        }
    }
    Ok(())
}
