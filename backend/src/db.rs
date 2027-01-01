use argon2::{
    Argon2, PasswordHasher,
    password_hash::{SaltString, rand_core::OsRng},
};
use secrecy::{ExposeSecret, SecretString};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use uuid::Uuid;

use crate::{
    config::{Config, NodeRole},
    error::{AppError, AppResult},
    models::NodeState,
};

pub(crate) async fn connect(config: &Config) -> AppResult<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect(config.database_url.expose_secret())
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

pub(crate) async fn initialize(pool: &PgPool, config: &Config) -> AppResult<()> {
    sqlx::query!(
        r#"INSERT INTO node_state
            (cluster_id, epoch, role, next_seq, applied_seq, reported_primary_seq)
        VALUES ($1, 1, $2, 1, 0, 0)
        ON CONFLICT (singleton) DO NOTHING"#,
        Uuid::new_v4(),
        config.initial_role.as_str()
    )
    .execute(pool)
    .await?;
    ensure_admin(pool, config).await
}

async fn ensure_admin(pool: &PgPool, config: &Config) -> AppResult<()> {
    let existing = sqlx::query_scalar!("SELECT EXISTS(SELECT 1 FROM admin_users) AS \"exists!\"",)
        .fetch_one(pool)
        .await?;
    if existing {
        let configured_user_exists = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM admin_users WHERE username = $1) AS "exists!""#,
            config.admin_username
        )
        .fetch_one(pool)
        .await?;
        if !configured_user_exists {
            return Err(AppError::Config(
                "ADMIN_USERNAME does not match the initialized administrator".to_owned(),
            ));
        }
        return Ok(());
    }

    let password = config.admin_password.clone();
    let password_hash = hash_password(password).await?;
    sqlx::query!(
        "INSERT INTO admin_users (id, username, password_hash) VALUES ($1, $2, $3)",
        Uuid::new_v4(),
        config.admin_username,
        password_hash
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn hash_password(password: SecretString) -> AppResult<String> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default().hash_password(password.expose_secret().as_bytes(), &salt)?;
        Ok::<String, argon2::password_hash::Error>(hash.to_string())
    })
    .await?
    .map_err(|error| AppError::Password(error.to_string()))
}

/// Reads the singleton cluster and replication state.
///
/// # Errors
/// Returns an error if the query fails or the singleton row is missing.
pub async fn node_state(pool: &PgPool) -> AppResult<NodeState> {
    Ok(sqlx::query_as!(
        NodeState,
        r#"SELECT cluster_id, epoch, role, next_seq, applied_seq,
            reported_primary_seq, last_sync_at, last_error
        FROM node_state WHERE singleton"#
    )
    .fetch_one(pool)
    .await?)
}

pub(crate) async fn lock_node_state(tx: &mut Transaction<'_, Postgres>) -> AppResult<NodeState> {
    Ok(sqlx::query_as!(
        NodeState,
        r#"SELECT cluster_id, epoch, role, next_seq, applied_seq,
            reported_primary_seq, last_sync_at, last_error
        FROM node_state WHERE singleton FOR UPDATE"#
    )
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) fn require_primary(state: &NodeState) -> AppResult<()> {
    if state.role()? != NodeRole::Primary {
        return Err(AppError::Forbidden(
            "this replica is read-only; promote it before writing",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use uuid::Uuid;

    use super::*;

    fn state(role: &str) -> NodeState {
        NodeState {
            cluster_id: Uuid::nil(),
            epoch: 1,
            role: role.to_owned(),
            next_seq: 1,
            applied_seq: 0,
            reported_primary_seq: 0,
            last_sync_at: Some(Utc::now()),
            last_error: None,
        }
    }

    #[test]
    fn only_primary_can_write() -> Result<(), Box<dyn std::error::Error>> {
        require_primary(&state("primary"))?;
        assert!(require_primary(&state("replica")).is_err());
        assert!(require_primary(&state("invalid")).is_err());
        Ok(())
    }
}
