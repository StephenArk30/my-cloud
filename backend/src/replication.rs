use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use futures_util::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

const MAX_CHANGES_BYTES: u64 = 16 * 1024 * 1024;

use crate::{
    config::{Config, NodeRole},
    db,
    error::{AppError, AppResult},
    events::insert_event,
    models::{
        DeleteEventPayload, EventType, FileEntry, NodeState, ReplicationEvent, UploadEventPayload,
    },
    state::AppState,
    storage::validate_sha256,
};

#[derive(Debug, Deserialize)]
pub struct ChangesQuery {
    after: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesResponse {
    pub cluster_id: Uuid,
    pub epoch: i64,
    pub primary_seq: i64,
    pub anchor: Option<ReplicationEvent>,
    pub events: Vec<ReplicationEvent>,
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/changes", axum::routing::get(changes))
        .route("/blobs/{sha256}", axum::routing::get(download_blob))
}

pub(crate) async fn changes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ChangesQuery>,
) -> AppResult<axum::Json<ChangesResponse>> {
    authorize_replication(&headers, &state.config)?;
    if query.after < 0 {
        return Err(AppError::BadRequest(
            "after must not be negative".to_owned(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let node = sqlx::query_as!(
        NodeState,
        r#"SELECT cluster_id, epoch, role, next_seq, applied_seq,
            reported_primary_seq, last_sync_at, last_error
        FROM node_state WHERE singleton"#
    )
    .fetch_one(&mut *tx)
    .await?;
    db::require_primary(&node)?;
    if query.after > node.applied_seq {
        return Err(AppError::Conflict(
            "replication cursor is ahead of primary".to_owned(),
        ));
    }
    let anchor = if query.after == 0 {
        None
    } else {
        Some(
            event_at(&mut *tx, query.after)
                .await?
                .ok_or(AppError::Conflict(
                    "replication anchor is missing".to_owned(),
                ))?,
        )
    };
    let events = sqlx::query_as!(
        ReplicationEvent,
        r#"SELECT seq, event_type, file_id, payload, payload_hash, created_at
        FROM replication_events WHERE seq > $1 ORDER BY seq LIMIT $2"#,
        query.after,
        state.config.replication_batch_size
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(axum::Json(ChangesResponse {
        cluster_id: node.cluster_id,
        epoch: node.epoch,
        primary_seq: node.applied_seq,
        anchor,
        events,
    }))
}

pub(crate) async fn download_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
) -> AppResult<Response<Body>> {
    authorize_replication(&headers, &state.config)?;
    let node = db::node_state(&state.pool).await?;
    db::require_primary(&node)?;
    validate_sha256(&sha256)?;
    let file = state.store.open(&sha256).await?;
    let size = file.metadata().await?.len();
    let mut response = Response::new(Body::from_stream(ReaderStream::new(file)));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    Ok(response)
}

#[must_use]
pub fn spawn_worker(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match db::node_state(&state.pool).await {
                Ok(node) if node.role().ok() == Some(NodeRole::Replica) => {
                    if let Err(error) = sync_once(&state).await {
                        tracing::warn!(error = %error, "replication failed");
                        if let Err(db_error) = record_error(&state, &error.to_string()).await {
                            tracing::error!(error = %db_error, "failed to record replication error");
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::error!(error = %error, "failed to read node role"),
            }
            tokio::time::sleep(state.config.replication_poll_interval).await;
        }
    })
}

/// Pulls and applies all currently available primary changes.
///
/// # Errors
/// Returns an error on authentication, network, integrity, divergence or database failures.
pub async fn sync_once(state: &AppState) -> AppResult<()> {
    let batch_size = usize::try_from(state.config.replication_batch_size)
        .map_err(|_| AppError::Config("invalid replication batch size".to_owned()))?;
    let primary_url =
        state.config.primary_url.as_ref().ok_or_else(|| {
            AppError::Config("PRIMARY_URL is required for replication".to_owned())
        })?;
    loop {
        let local = db::node_state(&state.pool).await?;
        if local.role()? != NodeRole::Replica {
            return Ok(());
        }
        let remote = fetch_changes(state, primary_url, local.applied_seq).await?;
        validate_remote(state, &local, &remote).await?;
        adopt_remote_identity(state, &local, &remote).await?;
        validate_event_order(
            local.applied_seq,
            remote.primary_seq,
            &remote.events,
            batch_size,
        )?;
        let batch_len = remote.events.len();
        for event in &remote.events {
            event.verify_hash()?;
            match EventType::parse(&event.event_type)? {
                EventType::Upload => {
                    let payload: UploadEventPayload =
                        serde_json::from_value(event.payload.clone())?;
                    if payload.file.id != event.file_id {
                        return Err(AppError::Conflict(
                            "upload event file ID mismatch".to_owned(),
                        ));
                    }
                    fetch_blob(state, primary_url, &payload.file).await?;
                }
                EventType::Delete => {}
            }
            apply_event(state, event).await?;
        }
        sqlx::query!(
            r#"UPDATE node_state SET reported_primary_seq = $1,
                last_sync_at = now(), last_error = NULL WHERE singleton AND role = 'replica'"#,
            remote.primary_seq
        )
        .execute(&state.pool)
        .await?;
        if batch_len < batch_size {
            return Ok(());
        }
    }
}

async fn fetch_changes(
    state: &AppState,
    primary_url: &reqwest::Url,
    after: i64,
) -> AppResult<ChangesResponse> {
    let response = state
        .http
        .get(replication_endpoint(
            primary_url,
            "/internal/replication/changes",
        )?)
        .query(&[("after", after)])
        .header(
            "x-replication-token",
            state.config.replication_token.expose_secret(),
        )
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?;
    read_bounded_json(response).await
}

async fn read_bounded_json<T: DeserializeOwned>(response: reqwest::Response) -> AppResult<T> {
    let max_size = usize::try_from(MAX_CHANGES_BYTES)
        .map_err(|_| AppError::Internal("invalid changes size limit".to_owned()))?;
    if response
        .content_length()
        .is_some_and(|size| size > MAX_CHANGES_BYTES)
    {
        return Err(AppError::PayloadTooLarge);
    }
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let new_size = body.len().saturating_add(chunk.len());
        if new_size > max_size {
            return Err(AppError::PayloadTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

async fn fetch_blob(
    state: &AppState,
    primary_url: &reqwest::Url,
    file: &FileEntry,
) -> AppResult<()> {
    validate_sha256(&file.sha256)?;
    let response = state
        .http
        .get(replication_endpoint(
            primary_url,
            &format!("/internal/replication/blobs/{}", file.sha256),
        )?)
        .header(
            "x-replication-token",
            state.config.replication_token.expose_secret(),
        )
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await?
        .error_for_status()?;
    let expected_size = u64::try_from(file.size_bytes)
        .map_err(|_| AppError::Conflict("negative blob size".to_owned()))?;
    let mut stream = response.bytes_stream();
    let mut temp = state.store.create_temp().await?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size = size.saturating_add(chunk.len() as u64);
        if size > expected_size {
            return Err(AppError::Conflict(
                "replica blob exceeds expected size".to_owned(),
            ));
        }
        hasher.update(&chunk);
        temp.file.write_all(&chunk).await?;
    }
    temp.file.flush().await?;
    let actual_hash = hex::encode(hasher.finalize());
    if size != expected_size || actual_hash != file.sha256 {
        return Err(AppError::Conflict(
            "replica blob failed integrity verification".to_owned(),
        ));
    }
    state.store.persist(temp, &file.sha256, size).await
}

async fn apply_event(state: &AppState, event: &ReplicationEvent) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let node = db::lock_node_state(&mut tx).await?;
    if node.role()? != NodeRole::Replica {
        return Err(AppError::Conflict(
            "node was promoted before replication event application".to_owned(),
        ));
    }
    if node.applied_seq.saturating_add(1) != event.seq {
        return Err(AppError::Conflict(format!(
            "expected event {}, received {}",
            node.applied_seq + 1,
            event.seq
        )));
    }

    match EventType::parse(&event.event_type)? {
        EventType::Upload => {
            let payload: UploadEventPayload = serde_json::from_value(event.payload.clone())?;
            let file = payload.file;
            sqlx::query!(
                r#"INSERT INTO files
                    (id, name, size_bytes, sha256, mime_type, status, created_at, updated_at)
                VALUES ($1, $2, $3, $4, $5, 'active', $6, $6)"#,
                file.id,
                file.name,
                file.size_bytes,
                file.sha256,
                file.mime_type,
                file.created_at
            )
            .execute(&mut *tx)
            .await?;
        }
        EventType::Delete => {
            let payload: DeleteEventPayload = serde_json::from_value(event.payload.clone())?;
            let result = sqlx::query!(
                r#"UPDATE files SET status = 'deleted', deleted_at = $2, updated_at = $2
                WHERE id = $1 AND status = 'active'"#,
                event.file_id,
                payload.deleted_at
            )
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() == 0 {
                return Err(AppError::Conflict(
                    "delete event references an unavailable file".to_owned(),
                ));
            }
        }
    }
    insert_event(&mut tx, event).await?;
    sqlx::query!(
        r#"UPDATE node_state SET next_seq = $1, applied_seq = $2,
            reported_primary_seq = GREATEST(reported_primary_seq, $2),
            last_sync_at = now(), last_error = NULL
        WHERE singleton AND role = 'replica'"#,
        event.seq + 1,
        event.seq
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn event_at<'a, E>(executor: E, seq: i64) -> AppResult<Option<ReplicationEvent>>
where
    E: sqlx::Executor<'a, Database = sqlx::Postgres>,
{
    Ok(sqlx::query_as!(
        ReplicationEvent,
        r#"SELECT seq, event_type, file_id, payload, payload_hash, created_at
        FROM replication_events WHERE seq = $1"#,
        seq
    )
    .fetch_optional(executor)
    .await?)
}

async fn validate_remote(
    state: &AppState,
    local: &NodeState,
    remote: &ChangesResponse,
) -> AppResult<()> {
    let fresh = local.applied_seq == 0 && local.next_seq == 1;
    if !fresh && local.cluster_id != remote.cluster_id {
        return Err(AppError::Conflict(
            "replication cluster ID mismatch".to_owned(),
        ));
    }
    if remote.primary_seq < local.applied_seq {
        return Err(AppError::Conflict(
            "new primary history is shorter than this replica".to_owned(),
        ));
    }
    if !fresh && remote.epoch < local.epoch {
        return Err(AppError::Conflict(
            "primary epoch moved backwards".to_owned(),
        ));
    }
    if !fresh && local.applied_seq > 0 {
        let remote_anchor = remote.anchor.as_ref().ok_or(AppError::Conflict(
            "new primary did not provide a history anchor".to_owned(),
        ))?;
        remote_anchor.verify_hash()?;
        if remote_anchor.seq != local.applied_seq {
            return Err(AppError::Conflict(
                "history anchor sequence mismatch".to_owned(),
            ));
        }
        let local_anchor =
            event_at(&state.pool, local.applied_seq)
                .await?
                .ok_or(AppError::Conflict(
                    "local history anchor is missing".to_owned(),
                ))?;
        if local_anchor.payload_hash != remote_anchor.payload_hash {
            return Err(AppError::Conflict(
                "primary and replica histories have diverged".to_owned(),
            ));
        }
    }
    Ok(())
}

async fn adopt_remote_identity(
    state: &AppState,
    local: &NodeState,
    remote: &ChangesResponse,
) -> AppResult<()> {
    let fresh = local.applied_seq == 0 && local.next_seq == 1;
    if fresh {
        sqlx::query!(
            r#"UPDATE node_state SET cluster_id = $1, epoch = $2
            WHERE singleton AND applied_seq = 0 AND role = 'replica' AND epoch <= $2"#,
            remote.cluster_id,
            remote.epoch
        )
        .execute(&state.pool)
        .await?;
    } else if remote.epoch > local.epoch {
        sqlx::query!(
            "UPDATE node_state SET epoch = $1 WHERE singleton AND role = 'replica' AND epoch < $1",
            remote.epoch
        )
        .execute(&state.pool)
        .await?;
    }
    Ok(())
}

fn validate_event_order(
    after: i64,
    primary_seq: i64,
    events: &[ReplicationEvent],
    batch_size: usize,
) -> AppResult<()> {
    if events.len() > batch_size {
        return Err(AppError::Conflict(
            "primary exceeded the agreed replication batch size".to_owned(),
        ));
    }
    let mut expected = after.saturating_add(1);
    for event in events {
        if event.seq != expected || event.seq > primary_seq {
            return Err(AppError::Conflict(format!(
                "non-contiguous replication batch at sequence {expected}"
            )));
        }
        expected = expected.saturating_add(1);
    }
    Ok(())
}

fn replication_endpoint(base: &reqwest::Url, path: &str) -> AppResult<reqwest::Url> {
    base.join(path)
        .map_err(|_| AppError::Config("could not construct replication URL".to_owned()))
}

fn authorize_replication(headers: &HeaderMap, config: &Config) -> AppResult<()> {
    let provided = headers
        .get("x-replication-token")
        .and_then(|value| value.to_str().ok())
        .ok_or(AppError::Unauthorized("missing replication token"))?;
    if !secrets_equal(provided, &config.replication_token) {
        return Err(AppError::Unauthorized("invalid replication token"));
    }
    Ok(())
}

#[must_use]
pub fn secrets_equal(provided: &str, expected: &SecretString) -> bool {
    let provided_hash = Sha256::digest(provided.as_bytes());
    let expected_hash = Sha256::digest(expected.expose_secret().as_bytes());
    provided_hash.ct_eq(&expected_hash).into()
}

async fn record_error(state: &AppState, message: &str) -> AppResult<()> {
    let bounded: String = message.chars().take(4000).collect();
    sqlx::query!(
        "UPDATE node_state SET last_error = $1 WHERE singleton AND role = 'replica'",
        bounded
    )
    .execute(&state.pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn event(seq: i64) -> ReplicationEvent {
        ReplicationEvent {
            seq,
            event_type: "delete".to_owned(),
            file_id: Uuid::nil(),
            payload: serde_json::json!({"deletedAt": Utc::now()}),
            payload_hash: "a".repeat(64),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn validates_contiguous_batches() {
        assert!(validate_event_order(0, 2, &[event(1), event(2)], 2).is_ok());
        assert!(validate_event_order(1, 2, &[event(1)], 2).is_err());
        assert!(validate_event_order(0, 1, &[event(2)], 2).is_err());
        assert!(validate_event_order(0, 0, &[event(1)], 2).is_err());
        assert!(validate_event_order(2, 2, &[], 2).is_ok());
        assert!(validate_event_order(0, 2, &[event(1), event(2)], 1).is_err());
    }

    #[test]
    fn token_comparison_uses_hashes() {
        let expected = SecretString::from("a-long-replication-secret".to_owned());
        assert!(secrets_equal("a-long-replication-secret", &expected));
        assert!(!secrets_equal("wrong", &expected));
        assert!(!secrets_equal("", &expected));
    }
}
