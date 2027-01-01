use axum::{
    Json,
    body::Body,
    extract::{FromRequestParts, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    response::{AppendHeaders, Response},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    auth::{AuthUser, StatusNoContent, hash_token, new_session_token},
    error::{AppError, AppResult},
    files::content_disposition,
    models::FileEntry,
    state::AppState,
};

const TICKET_TTL_MINUTES: i64 = 5;

#[derive(Debug, Deserialize)]
pub(crate) struct ContentQuery {
    ticket: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TicketResponse {
    ticket_id: Uuid,
    download_url: String,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
}

pub(crate) async fn issue_download_ticket(
    State(state): State<AppState>,
    user: AuthUser,
    Path(file_id): Path<Uuid>,
) -> AppResult<(AppendHeaders<[(String, String); 1]>, Json<TicketResponse>)> {
    load_active_file(&state, file_id).await?;
    sqlx::query!("DELETE FROM download_tickets WHERE expires_at <= now()")
        .execute(&state.pool)
        .await?;
    let ticket_id = Uuid::new_v4();
    let token = new_session_token();
    let token_hash = hash_token(&token);
    let expires_at = Utc::now() + Duration::minutes(TICKET_TTL_MINUTES);
    sqlx::query!(
        r#"INSERT INTO download_tickets (id, token_hash, file_id, user_id, expires_at)
        VALUES ($1, $2, $3, $4, $5)"#,
        ticket_id,
        token_hash,
        file_id,
        user.id,
        expires_at
    )
    .execute(&state.pool)
    .await?;
    Ok((
        AppendHeaders([("cache-control".to_owned(), "no-store".to_owned())]),
        Json(TicketResponse {
            ticket_id,
            download_url: format!("/api/v1/files/{file_id}/content?ticket={token}"),
            expires_at,
        }),
    ))
}

pub(crate) async fn revoke_download_ticket(
    State(state): State<AppState>,
    user: AuthUser,
    Path(ticket_id): Path<Uuid>,
) -> AppResult<StatusNoContent> {
    sqlx::query!(
        "DELETE FROM download_tickets WHERE id = $1 AND user_id = $2",
        ticket_id,
        user.id
    )
    .execute(&state.pool)
    .await?;
    Ok(StatusNoContent)
}

pub(crate) async fn download_content(
    State(state): State<AppState>,
    Path(file_id): Path<Uuid>,
    _auth: DownloadAuth,
    Query(query): Query<ContentQuery>,
    headers: HeaderMap,
) -> AppResult<Response<Body>> {
    if let Some(token) = query.ticket {
        validate_ticket(&state, file_id, &token).await?;
    }
    let file = load_active_file(&state, file_id).await?;
    let file_size = file_size_u64(&file)?;
    let range_header = headers.get(header::RANGE);
    let range = match range_header {
        Some(value) => {
            let value = value
                .to_str()
                .ok()
                .and_then(|value| parse_range(value, file_size));
            match value {
                Some(range) => Some(range),
                None => return range_not_satisfiable(file_size),
            }
        }
        None => None,
    };
    let content = state.store.open(&file.sha256).await?;
    let actual_size = content.metadata().await?.len();
    if actual_size != file_size_u64(&file)? {
        return Err(AppError::Conflict(
            "file size differs from its metadata".to_owned(),
        ));
    }
    match range {
        Some(range) => partial_response(&file, content, range).await,
        None => full_response(&file, content),
    }
}

#[derive(Debug)]
pub(crate) struct DownloadAuth;

impl FromRequestParts<AppState> for DownloadAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let has_ticket = parts
            .uri
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair.starts_with("ticket=")));
        if has_ticket {
            return Ok(Self);
        }
        AuthUser::from_request_parts(parts, state).await?;
        Ok(Self)
    }
}

async fn validate_ticket(state: &AppState, file_id: Uuid, token: &str) -> AppResult<()> {
    let token_hash = hash_token(token);
    let ticket_file = sqlx::query_scalar!(
        r#"SELECT file_id FROM download_tickets
        WHERE token_hash = $1 AND expires_at > now()"#,
        token_hash
    )
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized("invalid or expired download ticket"))?;
    if ticket_file != file_id {
        return Err(AppError::Unauthorized(
            "download ticket is not valid for this file",
        ));
    }
    Ok(())
}

async fn load_active_file(state: &AppState, file_id: Uuid) -> AppResult<FileEntry> {
    sqlx::query_as!(
        FileEntry,
        r#"SELECT id, name, size_bytes, sha256, mime_type, created_at
        FROM files WHERE id = $1 AND status = 'active'"#,
        file_id
    )
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound("file"))
}

fn full_response(file: &FileEntry, content: tokio::fs::File) -> AppResult<Response<Body>> {
    let mut response = Response::new(Body::from_stream(ReaderStream::new(content)));
    *response.status_mut() = StatusCode::OK;
    set_common_headers(&mut response, file)?;
    let length = u64::try_from(file.size_bytes)
        .map_err(|_| AppError::Internal("invalid file size in database".to_owned()))?;
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string())?,
    );
    Ok(response)
}

async fn partial_response(
    file: &FileEntry,
    mut content: tokio::fs::File,
    range: ByteRange,
) -> AppResult<Response<Body>> {
    let length = range.end - range.start + 1;
    content.seek(SeekFrom::Start(range.start)).await?;
    let mut response = Response::new(Body::from_stream(ReaderStream::new(content.take(length))));
    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    set_common_headers(&mut response, file)?;
    let size = u64::try_from(file.size_bytes)
        .map_err(|_| AppError::Internal("invalid file size in database".to_owned()))?;
    response.headers_mut().insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes {}-{}/{}", range.start, range.end, size))?,
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string())?,
    );
    Ok(response)
}

fn range_not_satisfiable(size: u64) -> AppResult<Response<Body>> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes */{size}"))?,
    );
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    Ok(response)
}

fn file_size_u64(file: &FileEntry) -> AppResult<u64> {
    u64::try_from(file.size_bytes)
        .map_err(|_| AppError::Internal("invalid file size in database".to_owned()))
}

fn set_common_headers(response: &mut Response<Body>, file: &FileEntry) -> AppResult<()> {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&file.mime_type)?,
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&content_disposition(&file.name))?,
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(())
}

fn parse_range(value: &str, size: u64) -> Option<ByteRange> {
    if size == 0 {
        return None;
    }
    let value = value.strip_prefix("bytes=")?;
    if value.contains(',') {
        return None;
    }
    let (start, end) = value.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        return Some(ByteRange {
            start: size.saturating_sub(suffix),
            end: size - 1,
        });
    }
    let start = start.parse::<u64>().ok()?;
    if start >= size {
        return None;
    }
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    if start > end {
        return None;
    }
    Some(ByteRange { start, end })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_ranges() {
        assert_eq!(
            parse_range("bytes=0-99", 1000),
            Some(ByteRange { start: 0, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=100-", 1000),
            Some(ByteRange {
                start: 100,
                end: 999
            })
        );
        assert_eq!(
            parse_range("bytes=-500", 1000),
            Some(ByteRange {
                start: 500,
                end: 999
            })
        );
        assert_eq!(
            parse_range("bytes=-5000", 1000),
            Some(ByteRange { start: 0, end: 999 })
        );
        assert_eq!(
            parse_range("bytes=900-5000", 1000),
            Some(ByteRange {
                start: 900,
                end: 999
            })
        );
    }

    #[test]
    fn rejects_invalid_ranges() {
        for value in [
            "bytes=1000-1001",
            "bytes=10-1",
            "bytes=-0",
            "bytes=0-1,5-6",
            "items=0-1",
            "bytes=a-b",
            "bytes=1-999999999999999999999999999999999999999999999999",
            "bytes=0-",
        ] {
            let size = if value == "bytes=0-" { 0 } else { 1000 };
            assert_eq!(parse_range(value, size), None, "accepted {value}");
        }
        assert_eq!(parse_range("bytes=0-0", 0), None);
    }
}
