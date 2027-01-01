use argon2::{Argon2, PasswordHash, PasswordVerifier, password_hash::Error as PasswordError};
use axum::{
    Json,
    extract::{FromRequestParts, State},
    http::{header::AUTHORIZATION, request::Parts},
};
use chrono::{Duration, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserResponse {
    pub id: Uuid,
    pub username: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub token: String,
    pub user: UserResponse,
}

#[derive(Debug, Serialize)]
pub struct SessionResponse {
    pub user: UserResponse,
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: Uuid,
    pub username: String,
    token_hash: String,
}

pub(crate) async fn login(
    State(state): State<AppState>,
    Json(request): Json<LoginRequest>,
) -> AppResult<Json<LoginResponse>> {
    let user = sqlx::query_as!(
        StoredUser,
        "SELECT id, username, password_hash FROM admin_users WHERE username = $1",
        request.username
    )
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized("invalid username or password"))?;

    let password = SecretString::from(request.password);
    let encoded_hash = user.password_hash.clone();
    let valid =
        tokio::task::spawn_blocking(move || verify_password(password, &encoded_hash)).await??;
    if !valid {
        return Err(AppError::Unauthorized("invalid username or password"));
    }

    sqlx::query!("DELETE FROM sessions WHERE expires_at <= now()")
        .execute(&state.pool)
        .await?;
    let token = new_session_token();
    let token_hash = hash_token(&token);
    let expires_at = Utc::now() + Duration::hours(state.config.session_ttl_hours);
    sqlx::query!(
        "INSERT INTO sessions (id, token_hash, user_id, expires_at) VALUES ($1, $2, $3, $4)",
        Uuid::new_v4(),
        token_hash,
        user.id,
        expires_at
    )
    .execute(&state.pool)
    .await?;

    Ok(Json(LoginResponse {
        token,
        user: UserResponse {
            id: user.id,
            username: user.username,
        },
    }))
}

pub(crate) async fn logout(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<StatusNoContent> {
    let mut tx = state.pool.begin().await?;
    sqlx::query!(
        "DELETE FROM sessions WHERE token_hash = $1",
        user.token_hash
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM download_tickets WHERE user_id = $1", user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusNoContent)
}

pub(crate) async fn session(user: AuthUser) -> Json<SessionResponse> {
    Json(SessionResponse {
        user: UserResponse {
            id: user.id,
            username: user.username,
        },
    })
}

#[derive(Debug)]
pub struct StatusNoContent;

impl axum::response::IntoResponse for StatusNoContent {
    fn into_response(self) -> axum::response::Response {
        axum::http::StatusCode::NO_CONTENT.into_response()
    }
}

#[derive(Debug)]
struct StoredUser {
    id: Uuid,
    username: String,
    password_hash: String,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|value| !value.is_empty())
            .ok_or(AppError::Unauthorized("missing bearer session"))?;
        let token_hash = hash_token(token);
        sqlx::query_as!(
            AuthUser,
            r#"SELECT admin_users.id, admin_users.username, sessions.token_hash
            FROM sessions
            JOIN admin_users ON admin_users.id = sessions.user_id
            WHERE sessions.token_hash = $1 AND sessions.expires_at > now()"#,
            token_hash
        )
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Unauthorized("invalid or expired session"))
    }
}

pub(crate) fn new_session_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(crate) fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn verify_password(password: SecretString, encoded_hash: &str) -> AppResult<bool> {
    let parsed =
        PasswordHash::new(encoded_hash).map_err(|error| AppError::Password(error.to_string()))?;
    let result =
        match Argon2::default().verify_password(password.expose_secret().as_bytes(), &parsed) {
            Ok(()) => Ok(true),
            Err(PasswordError::Password) => Ok(false),
            Err(error) => Err(AppError::Password(error.to_string())),
        };
    drop(password);
    result
}

#[cfg(test)]
mod tests {
    use argon2::{
        Argon2, PasswordHasher,
        password_hash::{SaltString, rand_core::OsRng},
    };

    use super::*;

    #[test]
    fn session_tokens_are_unique_and_hashed() {
        let first = new_session_token();
        let second = new_session_token();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert_eq!(hash_token(&first), hash_token(&first));
        assert_ne!(hash_token(&first), hash_token(&second));
        assert_eq!(hash_token(&first).len(), 64);
    }

    #[test]
    fn verifies_argon2id_passwords() -> Result<(), Box<dyn std::error::Error>> {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default()
            .hash_password(b"correct-password", &salt)
            .map_err(|error| AppError::Password(error.to_string()))?
            .to_string();
        assert!(verify_password(
            SecretString::from("correct-password".to_owned()),
            &hash
        )?);
        assert!(!verify_password(
            SecretString::from("wrong-password".to_owned()),
            &hash
        )?);
        assert!(verify_password(SecretString::from("password".to_owned()), "invalid").is_err());
        Ok(())
    }
}
