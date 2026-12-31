//! `bridge-harness` — debug CLI: send / read / agents.
//! Port of `src/cli/index.ts`.

use std::collections::BTreeMap;
use std::time::Duration;

use bridge_core::config::{
    get_project, is_default_local_broker, nats_url, PRESENCE_INTERVAL_MS,
};
use bridge_core::nats_client::{connect, decode_json, publish_json};
use bridge_core::spawn::{build_agent_command, spawn_agent_tab_default, AgentTool, SpawnRequest};
use bridge_core::subjects::subjects;
use bridge_core::types::{now_ms, RegistryEvent, RegistryEventType};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;

fn format_date(ts: i64) -> String {
    // ISO 8601 UTC, mirroring `new Date(ts).toISOString()`.
    let secs = ts.div_euclid(1000);
    let millis = ts.rem_euclid(1000);
    let (y, m, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

/// Days since 1970-01-01 -> civil date (Howard Hinnant's algorithm).
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, h as u32, mi as u32, s as u32)
}

async fn connect_to_broker() -> Result<async_nats::Client, String> {
    connect().await.map_err(|e| {
        let hint = if is_default_local_broker(&nats_url()) {
            "Start it with: nats-server -js -a 127.0.0.1"
        } else {
            "Check BRIDGE_NATS_URL."
        };
        format!("Could not connect to NATS ({e}). {hint}")
    })
}

/// Publish a registry event as "cli" and flush it to the broker.
async fn publish_registry(nc: &async_nats::Client, kind: RegistryEventType) -> Result<(), String> {
    let event = RegistryEvent {
        kind,
        agent_id: "cli".to_string(),
        display_name: "cli".to_string(),
        project: None,
        room: None,
        rooms: Vec::new(),
        aliases: Vec::new(),
        timestamp: now_ms(),
    };
    let payload = serde_json::to_value(&event).map_err(|e| e.to_string())?;
    publish_json(nc, subjects().registry().to_string(), payload).await?;
    nc.flush().await.map_err(|e| e.to_string())
}

/// Resolves on Ctrl+C, SIGTERM or the terminal closing.
#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut hup = signal(SignalKind::hangup()).expect("SIGHUP handler");
    tokio::select! {
        _ = int.recv() => {}
        _ = term.recv() => {}
        _ = hup.recv() => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

/// Print incoming DMs until interrupted. While watching, "cli" is a visible
/// peer: otherwise agents replying to it are told their message was dropped.
async fn watch_inbox(
    nc: &async_nats::Client,
    inbox: &mut async_nats::Subscriber,
) -> Result<(), String> {
    let mut registry = nc
        .subscribe(subjects().registry())
        .await
        .map_err(|e| e.to_string())?;
    publish_registry(nc, RegistryEventType::Join).await?;
    println!("Watching for messages (Ctrl+C to stop)...\n");

    let mut heartbeat = tokio::time::interval(Duration::from_millis(PRESENCE_INTERVAL_MS));
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = heartbeat.tick() => {
                let presence = serde_json::json!({ "agent": "cli", "status": "active" });
                publish_json(nc, subjects().presence().to_string(), presence).await?;
            }
            Some(msg) = registry.next() => {
                if serde_json::from_slice::<RegistryEvent>(&msg.payload)
                    .is_ok_and(|event| event.kind == RegistryEventType::WhoThere)
                {
                    publish_registry(nc, RegistryEventType::Here).await?;
                }
            }
            msg = inbox.next() => {
                let Some(msg) = msg else { break };
                if let Some(payload) = decode_json(&msg.payload) {
                    let from = payload.get("from").and_then(Value::as_str).unwrap_or("unknown");
                    let content = payload.get("content").and_then(Value::as_str).unwrap_or("");
                    let ts = payload.get("timestamp").and_then(Value::as_i64).unwrap_or_else(now_ms);
                    println!("[{}] {from}: {content}", format_date(ts));
                }
            }
        }
    }
    publish_registry(nc, RegistryEventType::Leave).await
}

async fn cmd_send(args: &[String]) -> Result<(), String> {
    let message = args.last().cloned().unwrap_or_default();
    if message.is_empty() {
        eprintln!("Usage: bridge send --room <room> <msg> | --to <agent> <msg>");
        std::process::exit(1);
    }
    let mut nc = connect_to_broker().await?;
    let project = get_project();

    let (subject, dest) = if let Some(idx) = args.iter().position(|a| a == "--room") {
        let dest = args.get(idx + 1).cloned().unwrap_or_default();
        (subjects().room(&project, &dest), dest)
    } else if let Some(idx) = args.iter().position(|a| a == "--to") {
        let dest = args.get(idx + 1).cloned().unwrap_or_default();
        (subjects().dm(&dest), dest)
    } else {
        eprintln!("Specify --room <room> or --to <agent>");
        std::process::exit(1);
    };

    let payload = serde_json::to_vec(&serde_json::json!({
        "from": "cli",
        "content": message,
        "timestamp": now_ms(),
    }))
    .unwrap();
    nc.publish(subject, payload.into())
        .await
        .map_err(|e| e.to_string())?;
    nc.flush().await.map_err(|e| e.to_string())?;
    nc.close().await.ok();
    println!("✓ Sent to {dest}: {message}");
    eprintln!(
        "note: sent as \"cli\". Replies are only shown while `bridge-harness read --watch` is running."
    );
    Ok(())
}

async fn cmd_read(args: &[String]) -> Result<(), String> {
    let watch = args.iter().any(|a| a == "--watch");
    let mut nc = connect_to_broker().await?;
    let mut inbox = nc
        .subscribe(subjects().dm("cli"))
        .await
        .map_err(|e| e.to_string())?;

    if watch {
        watch_inbox(&nc, &mut inbox).await?;
    } else {
        // Drain buffered messages with a short window.
        let mut messages: Vec<Value> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
        while let Ok(Some(msg)) = tokio::time::timeout_at(deadline, inbox.next()).await {
            if let Some(value) = decode_json(&msg.payload) {
                messages.push(value);
            }
        }
        nc.close().await.ok();
        if messages.is_empty() {
            println!("No pending messages.");
        } else {
            println!("{}", serde_json::to_string_pretty(&messages).unwrap_or_default());
        }
    }
    Ok(())
}

async fn cmd_agents() -> Result<(), String> {
    let mut nc = connect_to_broker().await?;
    let mut registry_sub = nc
        .subscribe(subjects().registry())
        .await
        .map_err(|e| e.to_string())?;

    // Heartbeats are 30s apart, so ask: every live agent answers "who-there"
    // with "here". Peers never add the asker to their roster.
    publish_registry(&nc, RegistryEventType::WhoThere).await?;

    let mut agents: BTreeMap<String, RegistryEvent> = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while let Ok(Some(msg)) = tokio::time::timeout_at(deadline, registry_sub.next()).await {
        if let Ok(event) = serde_json::from_slice::<RegistryEvent>(&msg.payload) {
            if event.kind == RegistryEventType::Here {
                agents.insert(event.agent_id.clone(), event);
            }
        }
    }
    nc.close().await.ok();

    if agents.is_empty() {
        println!("No active agents found.");
        return Ok(());
    }
    let width = |header: &str, value: fn(&RegistryEvent) -> &str| {
        agents
            .values()
            .map(|a| value(a).chars().count())
            .fold(header.len(), usize::max)
            + 2
    };
    let id_w = width("AGENT_ID", |a| &a.agent_id);
    let name_w = width("NAME", |a| &a.display_name);
    println!("{:<id_w$}{:<name_w$}PROJECT", "AGENT_ID", "NAME");
    for agent in agents.values() {
        println!(
            "{:<id_w$}{:<name_w$}{}",
            agent.agent_id,
            agent.display_name,
            agent.project.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

/// `bridge-harness spawn --tool <pi|claude> --name <handle> --task <text>
/// [--requester <id>] [--requester-display <name>]`
/// Used by the Pi extension (which stays TypeScript) to spawn via the Rust
/// core instead of duplicating the spawn logic.
fn cmd_spawn(args: &[String]) -> Result<(), String> {
    let flag = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|idx| args.get(idx + 1).cloned())
    };
    let tool = match flag("--tool").as_deref() {
        Some("pi") => AgentTool::Pi,
        Some("claude") => AgentTool::Claude,
        other => {
            return Err(format!(
                "spawn: --tool must be \"pi\" or \"claude\" (got {other:?})"
            ))
        }
    };
    let name = flag("--name").ok_or("spawn: --name is required")?;
    let task = flag("--task").ok_or("spawn: --task is required")?;
    let req = SpawnRequest {
        tool,
        name,
        task,
        requester: flag("--requester").unwrap_or_default(),
        requester_display: flag("--requester-display"),
    };
    let cmd = build_agent_command(&req);
    let result = spawn_agent_tab_default(&cmd);
    println!(
        "{}",
        serde_json::json!({
            "spawned": result.spawned,
            "backend": format!("{:?}", result.backend).to_lowercase(),
            "detail": result.detail,
            "manualCommand": result.manual_command,
            "shell": cmd.shell,
        })
    );
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = match args.split_first() {
        Some((first, rest)) => (first, rest),
        None => {
            println!("Usage: bridge <send|read|agents|spawn> [options]");
            std::process::exit(1);
        }
    };
    let result = match command.as_str() {
        "send" => cmd_send(rest).await,
        "read" => cmd_read(rest).await,
        "agents" => cmd_agents().await,
        "spawn" => cmd_spawn(rest),
        _ => {
            println!("Usage: bridge <send|read|agents|spawn> [options]");
            std::process::exit(1);
        }
    };
    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
