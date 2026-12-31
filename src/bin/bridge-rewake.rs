//! `bridge-rewake` — Stop hook that wakes an idle Claude Code session when a
//! bridge message arrives. Port of `hooks/bridge-rewake.js`.
//!
//! Races three wake paths: core subscriptions on `bridge.dm.claude-code` and
//! the project room, plus a durable JetStream pull consumer on
//! `bridge.dm.<agentId>` (delivers anything missed while the hook was
//! between exit and reconnect). First message wins: emit JSON
//! `{"systemMessage": "[Bridge] ..."}` on stdout and exit with code 2.

use std::time::Duration;

use bridge_core::config::get_project;
use bridge_core::nats_client::{connect, decode_json, durable_rewake_consumer};
use bridge_core::subjects::subjects;
use futures_util::StreamExt;

fn resolve_project() -> String {
    if let Ok(project) = std::env::var("BRIDGE_PROJECT") {
        if !project.is_empty() {
            return project;
        }
    }
    get_project()
}

/// The MCP server and this hook are children of the same Claude Code
/// process, so `ppid` yields the same agentId (`claude-code-<ppid>`) in both.
fn resolve_subjects() -> (String, String, String, String) {
    let project = resolve_project();
    let agent_id = std::env::var("BRIDGE_AGENT_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("claude-code-{}", unsafe { libc::getppid() }));
    let dm = subjects().dm(&agent_id);
    let canonical_dm = subjects().dm("claude-code");
    let room = subjects().room(&project, &project);
    eprintln!("[bridge-rewake] ppid={} dm={dm} room={room}", unsafe { libc::getppid() });
    (dm, canonical_dm, room, agent_id)
}

fn decode(payload: &[u8]) -> (String, String) {
    match decode_json(payload) {
        Some(value) => (
            value
                .get("from")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            value
                .get("content")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        None => ("unknown".to_string(), String::from_utf8_lossy(payload).into_owned()),
    }
}

fn wake_and_exit(text: String) -> ! {
    println!(
        "{}",
        serde_json::json!({ "systemMessage": format!("[Bridge] {text}") })
    );
    std::io::Write::flush(&mut std::io::stdout()).ok();
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    let mut backoff = Duration::from_secs(1);
    loop {
        if run_once().await {
            backoff = Duration::from_secs(1);
        } else {
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }
}

/// One connect attempt. Returns `true` when it got as far as a successful
/// connect (resetting the backoff), `false` on a connection error.
async fn run_once() -> bool {
    let nc = match connect().await {
        Ok(nc) => nc,
        Err(e) => {
            eprintln!("[bridge-rewake] connection error: {e}");
            return false;
        }
    };
    let (dm, canonical_dm, room, agent_id) = resolve_subjects();

    let mut canonical_sub = match nc.subscribe(canonical_dm.clone()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[bridge-rewake] subscribe {canonical_dm} failed: {e}");
            return false;
        }
    };
    let mut room_sub = match nc.subscribe(room).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[bridge-rewake] subscribe room failed: {e}");
            return false;
        }
    };

    // Durable consumer: anything that arrived while this hook was between
    // exit and reconnect is redelivered here, so no wake is missed. A short
    // debounce collapses a redelivered backlog into a single wake.
    let durable_task = if let Some(consumer) = durable_rewake_consumer(&nc, &agent_id).await {
        let nc = nc.clone();
        Some(tokio::spawn(async move {
            let mut stream = match consumer.stream().messages().await {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[bridge-rewake] durable consumer stream error: {e}");
                    return;
                }
            };
            let first = loop {
                match stream.next().await {
                    Some(Ok(m)) => break m,
                    Some(Err(e)) => eprintln!("[bridge-rewake] durable message error: {e}"),
                    None => return,
                }
            };
            let (from, content) = decode(&first.message.payload);
            let mut batch = vec![first];
            let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
            while let Ok(Some(item)) = tokio::time::timeout_at(deadline, stream.next()).await {
                batch.extend(item.ok());
            }
            let text = if batch.len() == 1 {
                format!("Mensaje de {from}: {content}")
            } else {
                format!(
                    "{} mensajes nuevos en tu inbox — usá la tool 'read' del MCP bridge-harness para verlos.",
                    batch.len()
                )
            };
            for m in &batch {
                let _ = m.ack().await;
            }
            // Exiting drops unsent acks, and the next hook would wake again for these.
            let _ = tokio::time::timeout(Duration::from_secs(2), nc.flush()).await;
            wake_and_exit(text);
        }))
    } else {
        // No JetStream: fall back to a core subscription on our DM subject.
        let mut dm_sub = match nc.subscribe(dm.clone()).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[bridge-rewake] subscribe {dm} failed: {e}");
                return false;
            }
        };
        let dm_agent = agent_id.clone();
        Some(tokio::spawn(async move {
            while let Some(msg) = dm_sub.next().await {
                let (from, content) = decode(&msg.payload);
                if from == dm_agent {
                    continue;
                }
                wake_and_exit(format!("Mensaje de {from}: {content}"));
            }
        }))
    };

    // Race the core wake paths against each other (and the durable consumer,
    // which exits the process itself). Core path: first qualifying message
    // wakes Claude.
    loop {
        tokio::select! {
            Some(msg) = canonical_sub.next() => {
                let (from, content) = decode(&msg.payload);
                if from != agent_id {
                    wake_and_exit(format!("Mensaje de {from}: {content}"));
                }
            }
            Some(msg) = room_sub.next() => {
                let (from, content) = decode(&msg.payload);
                if from != agent_id {
                    wake_and_exit(format!("Mensaje de {from}: {content}"));
                }
            }
            else => {
                // Subscriptions closed (connection dropped): retry.
                if let Some(task) = durable_task {
                    task.abort();
                }
                return false;
            }
        }
    }
}
