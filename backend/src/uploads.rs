use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    files::{record_upload, sanitize_filename, validate_mime_type},
    models::FileEntry,
    state::AppState,
    storage::validate_sha256,
};

pub const CHUNK_SIZE_BYTES: i64 = 8 * 1024 * 1024;
const UPLOAD_TTL_HOURS: i64 = 24;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateUploadRequest {
    filename: String,
    mime_type: String,
    size_bytes: i64,
    expected_sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateUploadResponse {
    upload_id: Uuid,
    chunk_size_bytes: i64,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct ChunkInfo {
    #[serde(rename = "offset")]
    offset: i64,
    #[serde(rename = "sizeBytes")]
    size: i64,
    #[serde(rename = "sha256")]
    sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadStatusResponse {
    upload_id: Uuid,
    status: String,
    filename: String,
    mime_type: String,
    size_bytes: i64,
    expected_sha256: String,
    chunk_size_bytes: i64,
    expires_at: DateTime<Utc>,
    received_chunks: Vec<ChunkInfo>,
    file: Option<FileEntry>,
}

#[derive(Debug, sqlx::FromRow)]
struct UploadSessionRow {
    id: Uuid,
    name: String,
    mime_type: String,
    size_bytes: i64,
    expected_sha256: String,
    status: String,
    result_file_id: Option<Uuid>,
    expires_at: DateTime<Utc>,
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/", axum::routing::post(create_upload))
        .route("/{id}", axum::routing::get(upload_status))
        .route("/{id}/chunks", axum::routing::put(upload_chunk))
        .route("/{id}/complete", axum::routing::post(complete_upload))
        .layer(axum::extract::DefaultBodyLimit::max(
            usize::try_from(CHUNK_SIZE_BYTES + 64 * 1024).unwrap_or(usize::MAX),
        ))
}

async fn create_upload(
    State(state): State<AppState>,
    user: AuthUser,
    Json(request): Json<CreateUploadRequest>,
) -> AppResult<(StatusCode, Json<CreateUploadResponse>)> {
    require_primary(&state).await?;
    let name = sanitize_filename(&request.filename)?;
    let mime_type = validate_mime_type(&request.mime_type)?;
    if request.size_bytes < 0
        || u64::try_from(request.size_bytes)
            .map_err(|_| AppError::BadRequest("invalid upload size".to_owned()))?
            > state.config.max_upload_bytes
    {
        return Err(AppError::BadRequest(
            "upload size exceeds the configured limit".to_owned(),
        ));
    }
    validate_sha256(&request.expected_sha256)?;
    let upload_id = Uuid::new_v4();
    let expires_at = Utc::now() + Duration::hours(UPLOAD_TTL_HOURS);
    sqlx::query!(
        r#"INSERT INTO upload_sessions
            (id, user_id, name, mime_type, size_bytes, expected_sha256, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        upload_id,
        user.id,
        name,
        mime_type,
        request.size_bytes,
        request.expected_sha256,
        expires_at
    )
    .execute(&state.pool)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(CreateUploadResponse {
            upload_id,
            chunk_size_bytes: CHUNK_SIZE_BYTES,
            expires_at,
        }),
    ))
}

async fn upload_status(
    State(state): State<AppState>,
    user: AuthUser,
    Path(upload_id): Path<Uuid>,
) -> AppResult<Json<UploadStatusResponse>> {
    let session = load_session(&state.pool, upload_id, user.id).await?;
    let file = match session.result_file_id {
        Some(file_id) => Some(load_file(&state.pool, file_id).await?),
        None => None,
    };
    if session.status == "completed" {
        return Ok(Json(status_response(&session, Vec::new(), file)));
    }
    if session.expires_at <= Utc::now() {
        expire_and_clean(&state, &session).await?;
        return Err(AppError::Gone("upload session expired"));
    }
    let rows = sqlx::query_as!(
        ChunkInfo,
        r#"SELECT chunk_offset AS offset, chunk_size AS size, chunk_sha256 AS sha256
        FROM upload_chunks WHERE upload_id = $1 ORDER BY chunk_offset"#,
        upload_id
    )
    .fetch_all(&state.pool)
    .await?;
    let mut valid = Vec::new();
    for chunk in rows {
        if state
            .store
            .verify_chunk(
                upload_id,
                chunk.offset,
                &chunk.sha256,
                u64::try_from(chunk.size)
                    .map_err(|_| AppError::Internal("invalid chunk size in database".to_owned()))?,
            )
            .await
            .is_ok()
        {
            valid.push(chunk);
        }
    }
    Ok(Json(status_response(&session, valid, file)))
}

async fn upload_chunk(
    State(state): State<AppState>,
    user: AuthUser,
    Path(upload_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<StatusCode> {
    require_primary(&state).await?;
    let offset = header_i64(&headers, "x-chunk-offset")?;
    let declared_size = header_i64(&headers, "x-chunk-size")?;
    let expected_hash = header_string(&headers, "x-chunk-sha256")?;
    validate_sha256(&expected_hash)?;
    if declared_size <= 0
        || body.len()
            != usize::try_from(declared_size)
                .map_err(|_| AppError::BadRequest("invalid chunk size".to_owned()))?
    {
        return Err(AppError::BadRequest(
            "chunk body length does not match X-Chunk-Size".to_owned(),
        ));
    }
    let actual_hash = hex::encode(Sha256::digest(&body));
    if actual_hash != expected_hash {
        return Err(AppError::Conflict("chunk SHA-256 mismatch".to_owned()));
    }
    let mut temp = state.store.create_temp().await?;
    temp.file.write_all(&body).await?;
    temp.file.flush().await?;
    store_chunk(
        &state,
        upload_id,
        user.id,
        offset,
        declared_size,
        expected_hash,
        temp,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn store_chunk(
    state: &AppState,
    upload_id: Uuid,
    user_id: Uuid,
    offset: i64,
    chunk_size: i64,
    sha256: String,
    temp: crate::storage::TempBlob,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let session = lock_session(&mut tx, upload_id, user_id).await?;
    ensure_active(&session)?;
    let expected_size = expected_chunk_size(session.size_bytes, offset)?;
    if chunk_size != expected_size {
        return Err(AppError::BadRequest(
            "chunk size does not match the expected fixed or tail size".to_owned(),
        ));
    }
    let end = offset
        .checked_add(chunk_size)
        .ok_or_else(|| AppError::BadRequest("chunk range overflows the file size".to_owned()))?;
    let overlaps = sqlx::query_scalar!(
        r#"SELECT EXISTS(
            SELECT 1 FROM upload_chunks
            WHERE upload_id = $1 AND chunk_offset < $2
              AND chunk_offset + chunk_size > $3 AND chunk_offset <> $3
        ) AS "overlaps!""#,
        upload_id,
        end,
        offset
    )
    .fetch_one(&mut *tx)
    .await?;
    if overlaps {
        return Err(AppError::Conflict(
            "chunk range overlaps an existing chunk".to_owned(),
        ));
    }
    let existing = sqlx::query_as!(
        ChunkInfo,
        r#"SELECT chunk_offset AS offset, chunk_size AS size, chunk_sha256 AS sha256
        FROM upload_chunks WHERE upload_id = $1 AND chunk_offset = $2"#,
        upload_id,
        offset
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(existing) = existing {
        if existing.size != chunk_size || existing.sha256 != sha256 {
            return Err(AppError::Conflict(
                "chunk offset already contains different content".to_owned(),
            ));
        }
        if state
            .store
            .verify_chunk(
                upload_id,
                offset,
                &sha256,
                u64::try_from(chunk_size)
                    .map_err(|_| AppError::BadRequest("invalid chunk size".to_owned()))?,
            )
            .await
            .is_ok()
        {
            return Ok(());
        }
        sqlx::query!(
            "DELETE FROM upload_chunks WHERE upload_id = $1 AND chunk_offset = $2",
            upload_id,
            offset
        )
        .execute(&mut *tx)
        .await?;
    }
    state.store.persist_chunk(upload_id, offset, temp).await?;
    sqlx::query!(
        r#"INSERT INTO upload_chunks (upload_id, chunk_offset, chunk_size, chunk_sha256)
        VALUES ($1, $2, $3, $4)"#,
        upload_id,
        offset,
        chunk_size,
        sha256
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn complete_upload(
    State(state): State<AppState>,
    user: AuthUser,
    Path(upload_id): Path<Uuid>,
) -> AppResult<(StatusCode, Json<FileEntry>)> {
    require_primary(&state).await?;
    let mut tx = state.pool.begin().await?;
    let session = lock_session(&mut tx, upload_id, user.id).await?;
    if session.status == "completed" {
        let file_id = session.result_file_id.ok_or_else(|| {
            AppError::Internal("completed upload is missing its result file".to_owned())
        })?;
        let file = load_file(&state.pool, file_id).await?;
        return Ok((StatusCode::OK, Json(file)));
    }
    ensure_active(&session)?;
    let chunks = sqlx::query_as!(
        ChunkInfo,
        r#"SELECT chunk_offset AS offset, chunk_size AS size, chunk_sha256 AS sha256
        FROM upload_chunks WHERE upload_id = $1 ORDER BY chunk_offset"#,
        upload_id
    )
    .fetch_all(&mut *tx)
    .await?;
    validate_chunk_coverage(session.size_bytes, &chunks)?;
    let mut temp = state.store.create_temp().await?;
    let mut whole_hasher = Sha256::new();
    let mut total = 0_u64;
    for chunk in &chunks {
        merge_chunk(
            &state,
            upload_id,
            chunk,
            &mut temp,
            &mut whole_hasher,
            &mut total,
        )
        .await?;
    }
    temp.file.flush().await?;
    if total
        != u64::try_from(session.size_bytes)
            .map_err(|_| AppError::Internal("invalid upload size in database".to_owned()))?
        || hex::encode(whole_hasher.finalize()) != session.expected_sha256
    {
        return Err(AppError::Conflict(
            "merged file size or SHA-256 mismatch".to_owned(),
        ));
    }
    let file = FileEntry {
        id: Uuid::new_v4(),
        name: session.name.clone(),
        size_bytes: session.size_bytes,
        sha256: session.expected_sha256.clone(),
        mime_type: session.mime_type.clone(),
        created_at: Utc::now(),
    };
    state.store.persist(temp, &file.sha256, total).await?;
    record_upload(&mut tx, &file).await?;
    sqlx::query!(
        r#"UPDATE upload_sessions SET status = 'completed', result_file_id = $2,
            completed_at = now(), updated_at = now() WHERE id = $1"#,
        upload_id,
        file.id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM upload_chunks WHERE upload_id = $1", upload_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    clean_completed(&state, upload_id).await;
    Ok((StatusCode::CREATED, Json(file)))
}

async fn merge_chunk(
    state: &AppState,
    upload_id: Uuid,
    chunk: &ChunkInfo,
    temp: &mut crate::storage::TempBlob,
    whole_hasher: &mut Sha256,
    total: &mut u64,
) -> AppResult<()> {
    let path = state.store.upload_chunk_path(upload_id, chunk.offset)?;
    let mut file = tokio::fs::File::open(path).await?;
    let mut chunk_hasher = Sha256::new();
    let mut chunk_size = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        chunk_size = chunk_size.saturating_add(count as u64);
        *total = total.saturating_add(count as u64);
        chunk_hasher.update(&buffer[..count]);
        whole_hasher.update(&buffer[..count]);
        temp.file.write_all(&buffer[..count]).await?;
    }
    if chunk_size
        != u64::try_from(chunk.size)
            .map_err(|_| AppError::Internal("invalid chunk size in database".to_owned()))?
        || hex::encode(chunk_hasher.finalize()) != chunk.sha256
    {
        return Err(AppError::Conflict(
            "stored chunk failed size or SHA-256 verification".to_owned(),
        ));
    }
    Ok(())
}

fn expected_chunk_size(file_size: i64, offset: i64) -> AppResult<i64> {
    if file_size <= 0 || offset < 0 || offset % CHUNK_SIZE_BYTES != 0 || offset >= file_size {
        return Err(AppError::BadRequest("invalid chunk offset".to_owned()));
    }
    Ok((file_size - offset).min(CHUNK_SIZE_BYTES))
}

fn validate_chunk_coverage(file_size: i64, chunks: &[ChunkInfo]) -> AppResult<()> {
    if file_size == 0 {
        return if chunks.is_empty() {
            Ok(())
        } else {
            Err(AppError::Conflict(
                "empty file cannot have chunks".to_owned(),
            ))
        };
    }
    let mut expected_offset = 0_i64;
    for chunk in chunks {
        if chunk.offset != expected_offset
            || chunk.size != expected_chunk_size(file_size, chunk.offset)?
        {
            return Err(AppError::Conflict(
                "upload has missing or overlapping chunks".to_owned(),
            ));
        }
        expected_offset = expected_offset
            .checked_add(chunk.size)
            .ok_or_else(|| AppError::Conflict("chunk coverage overflows file size".to_owned()))?;
    }
    if expected_offset != file_size {
        return Err(AppError::Conflict(
            "upload is incomplete; finish all chunks before completion".to_owned(),
        ));
    }
    Ok(())
}

fn status_response(
    session: &UploadSessionRow,
    chunks: Vec<ChunkInfo>,
    file: Option<FileEntry>,
) -> UploadStatusResponse {
    UploadStatusResponse {
        upload_id: session.id,
        status: session.status.clone(),
        filename: session.name.clone(),
        mime_type: session.mime_type.clone(),
        size_bytes: session.size_bytes,
        expected_sha256: session.expected_sha256.clone(),
        chunk_size_bytes: CHUNK_SIZE_BYTES,
        expires_at: session.expires_at,
        received_chunks: chunks,
        file,
    }
}

fn ensure_active(session: &UploadSessionRow) -> AppResult<()> {
    if session.status != "active" {
        return Err(AppError::Conflict(
            "upload session is not active".to_owned(),
        ));
    }
    if session.expires_at <= Utc::now() {
        return Err(AppError::Gone("upload session expired"));
    }
    Ok(())
}

async fn require_primary(state: &AppState) -> AppResult<()> {
    let node = db::node_state(&state.pool).await?;
    db::require_primary(&node)
}

async fn load_session(
    pool: &PgPool,
    upload_id: Uuid,
    user_id: Uuid,
) -> AppResult<UploadSessionRow> {
    sqlx::query_as!(
        UploadSessionRow,
        r#"SELECT id, name, mime_type, size_bytes, expected_sha256,
            status, result_file_id, expires_at
        FROM upload_sessions WHERE id = $1 AND user_id = $2"#,
        upload_id,
        user_id
    )
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("upload session"))
}

async fn lock_session(
    tx: &mut Transaction<'_, Postgres>,
    upload_id: Uuid,
    user_id: Uuid,
) -> AppResult<UploadSessionRow> {
    sqlx::query_as!(
        UploadSessionRow,
        r#"SELECT id, name, mime_type, size_bytes, expected_sha256,
            status, result_file_id, expires_at
        FROM upload_sessions WHERE id = $1 AND user_id = $2 FOR UPDATE"#,
        upload_id,
        user_id
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::NotFound("upload session"))
}

async fn load_file(pool: &PgPool, file_id: Uuid) -> AppResult<FileEntry> {
    sqlx::query_as!(
        FileEntry,
        r#"SELECT id, name, size_bytes, sha256, mime_type, created_at
        FROM files WHERE id = $1"#,
        file_id
    )
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("file"))
}

async fn expire_and_clean(state: &AppState, session: &UploadSessionRow) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query!(
        "UPDATE upload_sessions SET status = 'expired', updated_at = now() WHERE id = $1 AND status = 'active'",
        session.id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM upload_chunks WHERE upload_id = $1", session.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    clean_completed(state, session.id).await;
    Ok(())
}

async fn clean_completed(state: &AppState, upload_id: Uuid) {
    if let Err(error) = state.store.remove_upload(upload_id).await {
        tracing::warn!(%upload_id, %error, "failed to clean upload chunks");
        return;
    }
    if let Err(error) = sqlx::query!(
        "UPDATE upload_sessions SET cleaned_at = now() WHERE id = $1",
        upload_id
    )
    .execute(&state.pool)
    .await
    {
        tracing::warn!(%upload_id, %error, "failed to mark upload cleanup");
    }
}

/// Cleans a bounded set of expired or completed upload directories after restart.
///
/// # Errors
/// Returns an error when database expiration updates fail.
pub async fn recover_uploads(state: &AppState) -> AppResult<()> {
    let sessions = sqlx::query_as!(
        UploadSessionRow,
        r#"SELECT id, name, mime_type, size_bytes, expected_sha256,
            status, result_file_id, expires_at
        FROM upload_sessions
        WHERE (status = 'active' AND expires_at <= now())
           OR (status IN ('completed', 'expired') AND cleaned_at IS NULL)
        ORDER BY expires_at LIMIT 50"#
    )
    .fetch_all(&state.pool)
    .await?;
    for session in sessions {
        if session.status == "active" {
            expire_and_clean(state, &session).await?;
        } else {
            clean_completed(state, session.id).await;
        }
    }
    Ok(())
}

fn header_string(headers: &HeaderMap, name: &str) -> AppResult<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
        .ok_or_else(|| AppError::BadRequest(format!("missing {name} header")))
}

fn header_i64(headers: &HeaderMap, name: &str) -> AppResult<i64> {
    header_string(headers, name)?
        .parse()
        .map_err(|_| AppError::BadRequest(format!("invalid {name} header")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(offset: i64, size: i64) -> ChunkInfo {
        ChunkInfo {
            offset,
            size,
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn chunk_sizes_cover_file_boundaries() {
        assert_eq!(
            expected_chunk_size(CHUNK_SIZE_BYTES, 0).ok(),
            Some(CHUNK_SIZE_BYTES)
        );
        assert_eq!(
            expected_chunk_size(CHUNK_SIZE_BYTES + 1, CHUNK_SIZE_BYTES).ok(),
            Some(1)
        );
        assert!(expected_chunk_size(0, 0).is_err());
        assert!(expected_chunk_size(10, -1).is_err());
        assert!(expected_chunk_size(10, 1).is_err());
        assert!(expected_chunk_size(10, 10).is_err());
    }

    #[test]
    fn coverage_requires_contiguous_exact_chunks() {
        assert!(validate_chunk_coverage(0, &[]).is_ok());
        assert!(validate_chunk_coverage(CHUNK_SIZE_BYTES, &[chunk(0, CHUNK_SIZE_BYTES)]).is_ok());
        assert!(
            validate_chunk_coverage(
                CHUNK_SIZE_BYTES + 1,
                &[chunk(0, CHUNK_SIZE_BYTES), chunk(CHUNK_SIZE_BYTES, 1)]
            )
            .is_ok()
        );
        assert!(validate_chunk_coverage(CHUNK_SIZE_BYTES, &[]).is_err());
        assert!(validate_chunk_coverage(1, &[chunk(1, 1)]).is_err());
        assert!(validate_chunk_coverage(1, &[chunk(0, 0)]).is_err());
        assert!(validate_chunk_coverage(0, &[chunk(0, 1)]).is_err());
    }
}
