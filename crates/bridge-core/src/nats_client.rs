//! NATS / JetStream client layer. Port of the `nats`/`connect` usage in
//! `src/mcp-server/index.ts`, `src/shared/jetstream.ts`, and
//! `hooks/bridge-rewake.js`.
//!
//! `async-nats` has no `status()` stream, so reconnect detection is done by
//! polling `connection_state()` — equivalent in effect: on a transition
//! `Connected -> Disconnected -> Connected` the caller re-announces identity.

use std::time::Duration;

use async_nats::{connection::State, Client, ConnectOptions};
use crate::config::{nats_connect_options, nats_url};
use crate::jetstream_config::{dm_stream_config, DM_STREAM};
use crate::subjects::subjects;
use futures_util::StreamExt;

pub type NatsResult<T> = Result<T, String>;

/// Connect with the shared retry-forever policy. Waits for the first
/// connection, matching `waitOnFirstConnect: true`.
pub async fn connect() -> NatsResult<Client> {
    let options = nats_connect_options();
    let client = options.connect(nats_url()).await.map_err(|e| e.to_string())?;
    Ok(client)
}

pub async fn connect_to(url: &str) -> NatsResult<Client> {
    let client = ConnectOptions::new()
        .max_reconnects(None)
        .connect(url)
        .await
        .map_err(|e| e.to_string())?;
    Ok(client)
}

/// Publish a JSON payload as UTF-8 bytes (the TS `encode()` helper).
pub fn encode_json(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

pub fn decode_json(payload: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice(payload).ok()
}

pub async fn publish_json(
    client: &Client,
    subject: String,
    value: serde_json::Value,
) -> NatsResult<()> {
    client
        .publish(subject, encode_json(&value).into())
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Poll the connection state every 500ms; invoke `on_reconnect` when the
/// connection comes back after having been lost. Runs until the client
/// drops. Equivalent of `watchConnectionStatus()` in the TS original.
pub async fn watch_reconnects(client: &Client, on_reconnect: impl Fn() + Send + Sync + 'static) {
    // Only fire on a Disconnected -> Connected transition: the initial
    // connect is announced by the caller, mirroring watchConnectionStatus.
    let mut saw_disconnect = false;
    loop {
        match client.connection_state() {
            State::Connected if saw_disconnect => {
                saw_disconnect = false;
                on_reconnect();
            }
            State::Connected => {}
            State::Disconnected => {
                saw_disconnect = true;
            }
            State::Pending => {}
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Ensure the `BRIDGE_DM` stream exists (idempotent) — the JetStream half of
/// `ensureDmStream` / `tryGetDurableConsumer`. Errors when JetStream is not
/// enabled on the server.
pub async fn ensure_dm_stream(client: &Client) -> NatsResult<()> {
    let js = async_nats::jetstream::new(client.clone());
    if js.get_stream(DM_STREAM).await.is_ok() {
        return Ok(());
    }
    js.create_stream(dm_stream_config())
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Create (or reuse) the durable, new-only pull consumer the rewake hook
/// listens on. Returns the consumer; `None` when JetStream is unavailable,
/// in which case the caller falls back to a core subscription.
pub async fn durable_rewake_consumer(
    client: &Client,
    agent_id: &str,
) -> Option<async_nats::jetstream::consumer::PullConsumer> {
    let js = async_nats::jetstream::new(client.clone());
    // Retry a few times: a just-(re)started nats-server can answer 503 while
    // JetStream initializes.
    let mut stream_ready = false;
    for _ in 0..3 {
        if ensure_dm_stream(client).await.is_ok() {
            stream_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if !stream_ready {
        eprintln!("[bridge-rewake] JetStream unavailable, using core DM subscribe");
        return None;
    }

    let stream = match js.get_stream(DM_STREAM).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[bridge-rewake] could not get stream {DM_STREAM}: {e}");
            return None;
        }
    };
    let durable = format!("rewake-{agent_id}");
    let config = async_nats::jetstream::consumer::pull::Config {
        durable_name: Some(durable.clone()),
        filter_subject: subjects().dm(agent_id),
        deliver_policy: async_nats::jetstream::consumer::DeliverPolicy::New,
        ack_policy: async_nats::jetstream::consumer::AckPolicy::Explicit,
        ..Default::default()
    };
    match stream
        .get_or_create_consumer::<async_nats::jetstream::consumer::pull::Config>(&durable, config)
        .await
    {
        Ok(consumer) => Some(consumer),
        Err(e) => {
            eprintln!("[bridge-rewake] could not create durable consumer: {e}");
            None
        }
    }
}

/// Subscribe to a subject and forward every message to `handler`.
/// Runs forever; the caller owns the returned `JoinHandle`.
pub fn spawn_subscription<F>(
    client: Client,
    subject: String,
    handler: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(serde_json::Value) + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let mut subscriber = match client.subscribe(subject).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[bridge-harness] subscribe failed: {e}");
                return;
            }
        };
        while let Some(msg) = subscriber.next().await {
            if let Some(value) = decode_json(&msg.payload) {
                handler(value);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_round_trip() {
        let value = serde_json::json!({"from": "pi-1", "content": "hola"});
        let bytes = encode_json(&value);
        assert_eq!(decode_json(&bytes), Some(value));
    }

    #[test]
    fn decode_invalid_json_returns_none() {
        assert_eq!(decode_json(b"not json"), None);
    }

    #[test]
    fn dm_stream_config_via_client_layer_is_well_formed() {
        let cfg = dm_stream_config();
        assert_eq!(cfg.name, DM_STREAM);
        assert_eq!(cfg.subjects, vec!["bridge.dm.*".to_string()]);
    }
}
