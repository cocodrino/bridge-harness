//! JetStream stream configuration for DMs.
//!
//! Port of `src/shared/jetstream.ts`. DMs are captured by this stream so a
//! durable consumer (the rewake hook) can be redelivered anything it missed
//! during its restart, and offline recipients can catch up within the
//! retention window. Rooms are intentionally NOT captured (ephemeral).

pub const DM_STREAM: &str = "BRIDGE_DM";
pub const DM_MAX_AGE_MS: u64 = 30 * 60 * 1000; // 30 minutes
pub const DM_MAX_MSGS_PER_SUBJECT: i64 = 100;
pub const DM_MAX_BYTES: i64 = 64 * 1024 * 1024; // 64 MB

/// The `BRIDGE_DM` stream config, mirroring `dmStreamConfig()`.
/// `max_age` is expressed in nanoseconds (JetStream convention).
pub fn dm_stream_config() -> async_nats::jetstream::stream::Config {
    async_nats::jetstream::stream::Config {
        name: DM_STREAM.to_string(),
        subjects: vec!["bridge.dm.*".to_string()],
        storage: async_nats::jetstream::stream::StorageType::File,
        retention: async_nats::jetstream::stream::RetentionPolicy::Limits,
        max_messages_per_subject: DM_MAX_MSGS_PER_SUBJECT,
        max_age: std::time::Duration::from_millis(DM_MAX_AGE_MS),
        max_bytes: DM_MAX_BYTES,
        ..Default::default()
    }
}

/// Idempotently ensure the DM stream exists. Errors when JetStream is not
/// enabled on the server, so callers can warn and fall back to core-only.
/// Port of `ensureDmStream()`.
pub async fn ensure_dm_stream(client: &async_nats::Client) -> Result<(), String> {
    let js = async_nats::jetstream::new(client.clone());
    if js.get_stream(DM_STREAM).await.is_ok() {
        return Ok(());
    }
    js.create_stream(dm_stream_config())
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_stream_config_captures_only_dm_subjects() {
        let cfg = dm_stream_config();
        assert_eq!(cfg.name, DM_STREAM);
        assert_eq!(cfg.subjects, vec!["bridge.dm.*".to_string()]);
        assert_eq!(cfg.storage, async_nats::jetstream::stream::StorageType::File);
        assert_eq!(
            cfg.retention,
            async_nats::jetstream::stream::RetentionPolicy::Limits
        );
    }

    #[test]
    fn dm_stream_bounds_retention() {
        let cfg = dm_stream_config();
        assert_eq!(cfg.max_messages_per_subject, DM_MAX_MSGS_PER_SUBJECT);
        assert_eq!(cfg.max_bytes, DM_MAX_BYTES);
        // max_age is in nanoseconds: 30 minutes.
        assert_eq!(cfg.max_age, std::time::Duration::from_millis(DM_MAX_AGE_MS));
        assert_eq!(DM_MAX_AGE_MS, 30 * 60 * 1000);
    }
}
