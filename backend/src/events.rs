use sqlx::{Postgres, Transaction};

use crate::{error::AppResult, models::ReplicationEvent};

pub(crate) async fn insert_event(
    tx: &mut Transaction<'_, Postgres>,
    event: &ReplicationEvent,
) -> AppResult<()> {
    sqlx::query!(
        r#"INSERT INTO replication_events
            (seq, event_type, file_id, payload, payload_hash, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)"#,
        event.seq,
        event.event_type,
        event.file_id,
        event.payload,
        event.payload_hash,
        event.created_at
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}
