use axum::{Json, extract::State, http::HeaderMap};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    config::NodeRole,
    db,
    error::{AppError, AppResult},
    models::NodeState,
    replication::secrets_equal,
    state::AppState,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeStatusResponse {
    pub cluster_id: Uuid,
    pub epoch: i64,
    pub role: NodeRole,
    pub applied_seq: i64,
    pub primary_seq: i64,
    pub lag_seq: i64,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteRequest {
    cluster_id: Uuid,
    epoch: i64,
    confirmation: String,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/status", axum::routing::get(status))
        .route("/promote", axum::routing::post(promote))
}

pub(crate) async fn live() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

pub(crate) async fn ready(State(state): State<AppState>) -> AppResult<Json<HealthResponse>> {
    sqlx::query_scalar!("SELECT 1 AS \"one!\"")
        .fetch_one(&state.pool)
        .await?;
    db::node_state(&state.pool).await?;
    Ok(Json(HealthResponse { status: "ok" }))
}

pub(crate) async fn status(
    State(state): State<AppState>,
    _user: AuthUser,
) -> AppResult<Json<NodeStatusResponse>> {
    let node = db::node_state(&state.pool).await?;
    Ok(Json(status_from_state(&node)?))
}

pub(crate) async fn promote(
    State(state): State<AppState>,
    _user: AuthUser,
    headers: HeaderMap,
    Json(request): Json<PromoteRequest>,
) -> AppResult<Json<NodeStatusResponse>> {
    let token = headers
        .get("x-promotion-token")
        .and_then(|value| value.to_str().ok())
        .ok_or(AppError::Unauthorized("missing promotion token"))?;
    if !secrets_equal(token, &state.config.promotion_token) {
        return Err(AppError::Unauthorized("invalid promotion token"));
    }
    if request.confirmation != confirmation(request.cluster_id, request.epoch) {
        return Err(AppError::BadRequest(
            "confirmation must be promote:<cluster-id>:<epoch>".to_owned(),
        ));
    }

    let mut tx = state.pool.begin().await?;
    let node = db::lock_node_state(&mut tx).await?;
    if node.role()? != NodeRole::Replica {
        return Err(AppError::Conflict(
            "only a replica can be promoted".to_owned(),
        ));
    }
    if node.cluster_id != request.cluster_id || node.epoch != request.epoch {
        return Err(AppError::Conflict(
            "cluster ID or epoch changed; refresh status before promotion".to_owned(),
        ));
    }
    let new_epoch = node
        .epoch
        .checked_add(1)
        .ok_or_else(|| AppError::Conflict("epoch overflow".to_owned()))?;
    sqlx::query!(
        r#"UPDATE node_state SET role = 'primary', epoch = $1,
            reported_primary_seq = applied_seq, last_sync_at = now(), last_error = NULL
        WHERE singleton AND role = 'replica'"#,
        new_epoch
    )
    .execute(&mut *tx)
    .await?;
    let updated = NodeState {
        epoch: new_epoch,
        role: NodeRole::Primary.as_str().to_owned(),
        reported_primary_seq: node.applied_seq,
        last_sync_at: Some(Utc::now()),
        last_error: None,
        ..node
    };
    tx.commit().await?;
    Ok(Json(status_from_state(&updated)?))
}

fn status_from_state(node: &NodeState) -> AppResult<NodeStatusResponse> {
    let role = node.role()?;
    let primary_seq = match role {
        NodeRole::Primary => node.applied_seq,
        NodeRole::Replica => node.reported_primary_seq.max(node.applied_seq),
    };
    Ok(NodeStatusResponse {
        cluster_id: node.cluster_id,
        epoch: node.epoch,
        role,
        applied_seq: node.applied_seq,
        primary_seq,
        lag_seq: primary_seq.saturating_sub(node.applied_seq),
        last_sync_at: node.last_sync_at,
        last_error: node.last_error.clone(),
    })
}

fn confirmation(cluster_id: Uuid, epoch: i64) -> String {
    format!("promote:{cluster_id}:{epoch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: &str, applied: i64, reported: i64) -> NodeState {
        NodeState {
            cluster_id: Uuid::nil(),
            epoch: 3,
            role: role.to_owned(),
            next_seq: applied + 1,
            applied_seq: applied,
            reported_primary_seq: reported,
            last_sync_at: None,
            last_error: None,
        }
    }

    #[test]
    fn computes_primary_and_replica_lag() -> Result<(), Box<dyn std::error::Error>> {
        let primary = status_from_state(&node("primary", 9, 0))?;
        assert_eq!(primary.primary_seq, 9);
        assert_eq!(primary.lag_seq, 0);
        let replica = status_from_state(&node("replica", 4, 9))?;
        assert_eq!(replica.lag_seq, 5);
        let ahead = status_from_state(&node("replica", 9, 4))?;
        assert_eq!(ahead.primary_seq, 9);
        assert_eq!(ahead.lag_seq, 0);
        Ok(())
    }

    #[test]
    fn confirmation_binds_cluster_and_epoch() {
        let id = Uuid::new_v4();
        assert_eq!(confirmation(id, 7), format!("promote:{id}:7"));
    }
}
