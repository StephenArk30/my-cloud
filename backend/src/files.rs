use axum::{
    Json,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::StatusCode,
    routing::{delete, get},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{
    auth::{AuthUser, StatusNoContent},
    db,
    error::{AppError, AppResult},
    events::insert_event,
    models::{FileEntry, FileListResponse, ReplicationEvent},
    state::AppState,
};

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ListCursor {
    created_at: DateTime<Utc>,
    id: Uuid,
}

pub fn routes(max_upload_bytes: u64) -> axum::Router<AppState> {
    let body_limit =
        usize::try_from(max_upload_bytes.saturating_add(1024 * 1024)).unwrap_or(usize::MAX);
    axum::Router::new()
        .route("/", get(list_files).post(upload_file))
        .route("/{id}/content", get(crate::downloads::download_content))
        .route(
            "/{id}/download-ticket",
            axum::routing::post(crate::downloads::issue_download_ticket),
        )
        .route("/{id}", delete(delete_file))
        .layer(DefaultBodyLimit::max(body_limit))
}

pub(crate) async fn upload_file(
    State(state): State<AppState>,
    _user: AuthUser,
    mut multipart: Multipart,
) -> AppResult<(StatusCode, Json<FileEntry>)> {
    let initial_node = db::node_state(&state.pool).await?;
    db::require_primary(&initial_node)?;
    let mut uploaded = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|error| AppError::Multipart(error.to_string()))?
    {
        if field.name() != Some("file") {
            continue;
        }
        if uploaded.is_some() {
            return Err(AppError::BadRequest(
                "only one file field is allowed".to_owned(),
            ));
        }
        let name = sanitize_filename(field.file_name().unwrap_or_default())?;
        let mime_type = field.content_type().map_or_else(
            || mime::APPLICATION_OCTET_STREAM.to_string(),
            ToString::to_string,
        );
        if mime_type.len() > 255 {
            return Err(AppError::BadRequest(
                "Content-Type cannot exceed 255 bytes".to_owned(),
            ));
        }
        let mut temp = state.store.create_temp().await?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|error| AppError::Multipart(error.to_string()))?
        {
            size = size.saturating_add(chunk.len() as u64);
            if size > state.config.max_upload_bytes {
                return Err(AppError::PayloadTooLarge);
            }
            hasher.update(&chunk);
            temp.file.write_all(&chunk).await?;
        }
        temp.file.flush().await?;
        let sha256 = hex::encode(hasher.finalize());
        state.store.persist(temp, &sha256, size).await?;
        uploaded = Some((name, mime_type, sha256, size));
    }

    let (name, mime_type, sha256, size) = uploaded
        .ok_or_else(|| AppError::BadRequest("multipart field 'file' is required".to_owned()))?;
    let file = FileEntry {
        id: Uuid::new_v4(),
        name,
        size_bytes: i64::try_from(size)
            .map_err(|_| AppError::BadRequest("file is too large".to_owned()))?,
        sha256,
        mime_type,
        created_at: Utc::now(),
    };

    let mut tx = state.pool.begin().await?;
    record_upload(&mut tx, &file).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(file)))
}

pub(crate) async fn record_upload(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    file: &FileEntry,
) -> AppResult<()> {
    let node = db::lock_node_state(tx).await?;
    db::require_primary(&node)?;
    let event = ReplicationEvent::upload(node.next_seq, file)?;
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
    .execute(&mut **tx)
    .await?;
    insert_event(tx, &event).await?;
    sqlx::query!(
        r#"UPDATE node_state SET next_seq = $1, applied_seq = $2,
            reported_primary_seq = $2, last_error = NULL WHERE singleton"#,
        node.next_seq + 1,
        node.next_seq
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn list_files(
    State(state): State<AppState>,
    _user: AuthUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<FileListResponse>> {
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(AppError::BadRequest(
            "limit must be between 1 and 100".to_owned(),
        ));
    }
    let limit_usize =
        usize::try_from(limit).map_err(|_| AppError::BadRequest("invalid limit".to_owned()))?;
    let cursor = query.cursor.as_deref().map(decode_cursor).transpose()?;
    let cursor_time = cursor.as_ref().map(|value| value.created_at);
    let cursor_id = cursor.as_ref().map(|value| value.id);
    let mut files = sqlx::query_as!(
        FileEntry,
        r#"SELECT id, name, size_bytes, sha256, mime_type, created_at
        FROM files
        WHERE status = 'active'
          AND ($1::timestamptz IS NULL
            OR created_at < $1
            OR (created_at = $1 AND id < $2::uuid))
        ORDER BY created_at DESC, id DESC
        LIMIT $3"#,
        cursor_time,
        cursor_id,
        limit + 1
    )
    .fetch_all(&state.pool)
    .await?;
    let has_more = files.len() > limit_usize;
    files.truncate(limit_usize);
    let next_cursor = if has_more {
        files.last().map(|file| {
            encode_cursor(&ListCursor {
                created_at: file.created_at,
                id: file.id,
            })
        })
    } else {
        None
    };
    Ok(Json(FileListResponse { files, next_cursor }))
}

pub(crate) async fn delete_file(
    State(state): State<AppState>,
    _user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusNoContent> {
    let mut tx = state.pool.begin().await?;
    let node = db::lock_node_state(&mut tx).await?;
    db::require_primary(&node)?;
    let deleted_at = Utc::now();
    let result = sqlx::query!(
        r#"UPDATE files SET status = 'deleted', deleted_at = $2, updated_at = $2
        WHERE id = $1 AND status = 'active'"#,
        id,
        deleted_at
    )
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("file"));
    }
    sqlx::query!("DELETE FROM download_tickets WHERE file_id = $1", id)
        .execute(&mut *tx)
        .await?;
    let event = ReplicationEvent::delete(node.next_seq, id, deleted_at)?;
    insert_event(&mut tx, &event).await?;
    sqlx::query!(
        r#"UPDATE node_state SET next_seq = $1, applied_seq = $2,
            reported_primary_seq = $2, last_error = NULL WHERE singleton"#,
        node.next_seq + 1,
        node.next_seq
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusNoContent)
}

pub(crate) fn validate_mime_type(value: &str) -> AppResult<String> {
    if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
        return Err(AppError::BadRequest("invalid MIME type".to_owned()));
    }
    value
        .parse::<mime::Mime>()
        .map_err(|_| AppError::BadRequest("invalid MIME type".to_owned()))?;
    Ok(value.to_owned())
}

pub(crate) fn sanitize_filename(filename: &str) -> AppResult<String> {
    let basename = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    if basename.is_empty()
        || basename.len() > 1024
        || matches!(basename, "." | "..")
        || basename.chars().any(char::is_control)
    {
        return Err(AppError::BadRequest("invalid file name".to_owned()));
    }
    Ok(basename.to_owned())
}

fn encode_cursor(cursor: &ListCursor) -> String {
    serde_json::to_vec(cursor).map_or_else(|_| String::new(), |json| URL_SAFE_NO_PAD.encode(json))
}

fn decode_cursor(value: &str) -> AppResult<ListCursor> {
    let json = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| AppError::BadRequest("invalid cursor".to_owned()))?;
    serde_json::from_slice(&json).map_err(|_| AppError::BadRequest("invalid cursor".to_owned()))
}

pub(crate) fn content_disposition(filename: &str) -> String {
    let encoded: String = filename.bytes().fold(String::new(), |mut output, byte| {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            )
        {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push_str(&hex::encode_upper([byte]));
        }
        output
    });
    format!("attachment; filename=\"download\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_cannot_escape_storage_or_headers() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(sanitize_filename("../../document.txt")?, "document.txt");
        assert_eq!(sanitize_filename("folder\\report.pdf")?, "report.pdf");
        assert!(sanitize_filename("").is_err());
        assert!(sanitize_filename("..").is_err());
        assert!(sanitize_filename("bad\nname").is_err());
        Ok(())
    }

    #[test]
    fn validates_mime_types() {
        assert!(validate_mime_type("text/plain").is_ok());
        assert!(validate_mime_type("").is_err());
        assert!(validate_mime_type("not a mime").is_err());
        assert!(validate_mime_type(&"a".repeat(256)).is_err());
        assert!(validate_mime_type("text/plain\n").is_err());
    }

    #[test]
    fn cursor_round_trip_and_validation() -> Result<(), Box<dyn std::error::Error>> {
        let cursor = ListCursor {
            created_at: Utc::now(),
            id: Uuid::new_v4(),
        };
        let encoded = encode_cursor(&cursor);
        let decoded = decode_cursor(&encoded)?;
        assert_eq!(decoded.id, cursor.id);
        assert_eq!(decoded.created_at, cursor.created_at);
        assert!(decode_cursor("not-base64!").is_err());
        Ok(())
    }

    #[test]
    fn disposition_uses_safe_rfc5987_encoding() {
        assert_eq!(
            content_disposition("a b.txt"),
            "attachment; filename=\"download\"; filename*=UTF-8''a%20b.txt"
        );
        assert!(content_disposition("报告.txt").contains("%E6%8A%A5%E5%91%8A.txt"));
    }
}
