use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, Response, StatusCode, header},
};
use http_body_util::BodyExt;
use my_cloud_backend::{
    app,
    config::{Config, NodeRole},
    db,
    models::{FileEntry, FileListResponse, ReplicationEvent},
    replication,
    state::AppState,
};
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

const ADMIN_PASSWORD: &str = "integration-admin-password";
const REPLICATION_TOKEN: &str = "integration-replication-token-32-bytes";
const PROMOTION_TOKEN: &str = "integration-promotion-token-32-bytes";

struct TestNode {
    state: AppState,
    admin: PgPool,
    database: String,
    _temp: TempDir,
}

impl TestNode {
    async fn new(
        role: NodeRole,
        primary_url: Option<reqwest::Url>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let admin_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://mycloud:development-only-password@127.0.0.1:55432/mycloud".to_owned()
        });
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("mycloud_test_{}", Uuid::new_v4().simple());
        sqlx::query(&format!(r#"CREATE DATABASE "{database}""#))
            .execute(&admin)
            .await?;
        let mut database_url = reqwest::Url::parse(&admin_url)?;
        database_url.set_path(&database);
        let temp = TempDir::new()?;
        let config = Config {
            bind_addr: "127.0.0.1:0".parse()?,
            database_url: SecretString::from(database_url.to_string()),
            data_dir: temp.path().join("blobs"),
            web_dist: temp.path().join("web"),
            admin_username: "admin".to_owned(),
            admin_password: SecretString::from(ADMIN_PASSWORD.to_owned()),
            replication_token: SecretString::from(REPLICATION_TOKEN.to_owned()),
            promotion_token: SecretString::from(PROMOTION_TOKEN.to_owned()),
            initial_role: role,
            primary_url,
            max_upload_bytes: 1024 * 1024,
            session_ttl_hours: 1,
            replication_batch_size: 2,
            replication_poll_interval: Duration::from_millis(10),
        };
        let state = AppState::from_config(config).await?;
        Ok(Self {
            state,
            admin,
            database,
            _temp: temp,
        })
    }

    async fn serve(
        &self,
    ) -> Result<(reqwest::Url, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = app::build(self.state.clone());
        let handle = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                tracing::error!(%error, "test server failed");
            }
        });
        Ok((reqwest::Url::parse(&format!("http://{address}"))?, handle))
    }

    fn router(&self) -> Router {
        app::build(self.state.clone())
    }

    async fn cleanup(self) {
        self.state.pool.close().await;
        let _ = sqlx::query(&format!(
            r#"DROP DATABASE "{}" WITH (FORCE)"#,
            self.database
        ))
        .execute(&self.admin)
        .await;
        self.admin.close().await;
    }
}

async fn request(
    router: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Body,
    content_type: Option<&str>,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    Ok(router.clone().oneshot(builder.body(body)?).await?)
}

async fn json_body<T: DeserializeOwned>(
    response: Response<Body>,
) -> Result<T, Box<dyn std::error::Error>> {
    let body = response.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&body)?)
}

async fn text_body(response: Response<Body>) -> Result<String, Box<dyn std::error::Error>> {
    let body = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(body.to_vec())?)
}

async fn login(router: &Router) -> Result<String, Box<dyn std::error::Error>> {
    let response = request(
        router,
        "POST",
        "/api/v1/auth/login",
        None,
        Body::from(serde_json::json!({"username":"admin","password":ADMIN_PASSWORD}).to_string()),
        Some("application/json"),
    )
    .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = json_body(response).await?;
    let token = body["token"].as_str().ok_or("missing token")?;
    Ok(token.to_owned())
}

fn multipart(filename: &str, content: &str) -> Body {
    Body::from(format!(
        "--drive-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n--drive-boundary--\r\n"
    ))
}

async fn upload(
    router: &Router,
    token: &str,
    filename: &str,
    content: &str,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    request(
        router,
        "POST",
        "/api/v1/files",
        Some(token),
        multipart(filename, content),
        Some("multipart/form-data; boundary=drive-boundary"),
    )
    .await
}

async fn assert_no_payload_blobs(node: &TestNode) -> Result<(), Box<dyn std::error::Error>> {
    let root = &node.state.config.data_dir;
    let mut entries = tokio::fs::read_dir(root).await?;
    while let Some(entry) = entries.next_entry().await? {
        assert_eq!(entry.file_name().to_string_lossy(), "tmp");
    }
    let mut temp = tokio::fs::read_dir(root.join("tmp")).await?;
    assert!(temp.next_entry().await?.is_none());
    Ok(())
}

async fn assert_blob_absent(
    node: &TestNode,
    content: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let sha256 = hex::encode(Sha256::digest(content));
    let path = node.state.config.data_dir.join(&sha256[..2]).join(sha256);
    assert!(!path.exists());
    let mut temp = tokio::fs::read_dir(node.state.config.data_dir.join("tmp")).await?;
    assert!(temp.next_entry().await?.is_none());
    Ok(())
}

async fn verify_replica(
    primary: &TestNode,
    replica: &TestNode,
    file: &FileEntry,
) -> Result<String, Box<dyn std::error::Error>> {
    replication::sync_once(&replica.state).await?;
    let replica_state = db::node_state(&replica.state.pool).await?;
    assert_eq!(replica_state.applied_seq, 1);
    assert_eq!(
        replica_state.cluster_id,
        db::node_state(&primary.state.pool).await?.cluster_id
    );
    let router = replica.router();
    let token = login(&router).await?;
    let list = request(
        &router,
        "GET",
        "/api/v1/files?limit=100",
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    let listed: FileListResponse = json_body(list).await?;
    assert_eq!(listed.files.len(), 1);
    assert_eq!(listed.files[0].name, "hello.txt");

    let download = request(
        &router,
        "GET",
        &format!("/api/v1/files/{}/content", file.id),
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(text_body(download).await?, "hello primary");
    let rejected_write = upload(&router, &token, "forbidden.txt", "no").await?;
    assert_eq!(rejected_write.status(), StatusCode::FORBIDDEN);
    assert_blob_absent(replica, b"no").await?;
    Ok(token)
}

async fn promote_replica(
    replica: &TestNode,
    token: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let router = replica.router();
    let status = request(
        &router,
        "GET",
        "/api/v1/node/status",
        Some(token),
        Body::empty(),
        None,
    )
    .await?;
    let node: serde_json::Value = json_body(status).await?;
    let promotion = Request::builder()
        .method("POST")
        .uri("/api/v1/node/promote")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-promotion-token", PROMOTION_TOKEN);
    let body = serde_json::json!({
        "clusterId": node["clusterId"],
        "epoch": node["epoch"],
        "confirmation": format!("promote:{}:{}", node["clusterId"].as_str().ok_or("missing cluster")?, node["epoch"])
    });
    let promoted = router
        .oneshot(promotion.body(Body::from(body.to_string()))?)
        .await?;
    assert_eq!(promoted.status(), StatusCode::OK);
    assert_eq!(
        db::node_state(&replica.state.pool).await?.role()?,
        NodeRole::Primary
    );
    assert_eq!(db::node_state(&replica.state.pool).await?.epoch, 2);
    Ok(())
}

async fn promotion_attempt(
    router: &Router,
    session: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v1/node/promote")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header("x-promotion-token", token);
    }
    Ok(router
        .clone()
        .oneshot(builder.body(Body::from(body.to_string()))?)
        .await?)
}

#[tokio::test]
async fn validates_promotion_safeguards() -> Result<(), Box<dyn std::error::Error>> {
    let replica = TestNode::new(
        NodeRole::Replica,
        Some(reqwest::Url::parse("http://127.0.0.1:1")?),
    )
    .await?;
    let router = replica.router();
    let session = login(&router).await?;
    let status = request(
        &router,
        "GET",
        "/api/v1/node/status",
        Some(&session),
        Body::empty(),
        None,
    )
    .await?;
    let node: serde_json::Value = json_body(status).await?;
    let cluster = node["clusterId"].as_str().ok_or("missing cluster")?;
    let epoch = node["epoch"].as_i64().ok_or("missing epoch")?;
    let body = |epoch_value, confirmation: &str| {
        serde_json::json!({
            "clusterId": cluster,
            "epoch": epoch_value,
            "confirmation": confirmation,
        })
    };
    let valid_confirmation = format!("promote:{cluster}:{epoch}");
    let valid_body = body(epoch, &valid_confirmation);

    let missing = promotion_attempt(&router, &session, None, valid_body.clone()).await?;
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    let invalid = promotion_attempt(&router, &session, Some("wrong"), valid_body.clone()).await?;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    let confirmation = promotion_attempt(
        &router,
        &session,
        Some(PROMOTION_TOKEN),
        body(epoch, "wrong"),
    )
    .await?;
    assert_eq!(confirmation.status(), StatusCode::BAD_REQUEST);
    let stale = promotion_attempt(
        &router,
        &session,
        Some(PROMOTION_TOKEN),
        body(epoch + 1, &format!("promote:{cluster}:{}", epoch + 1)),
    )
    .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let promoted =
        promotion_attempt(&router, &session, Some(PROMOTION_TOKEN), valid_body.clone()).await?;
    assert_eq!(promoted.status(), StatusCode::OK);
    let duplicate = promotion_attempt(&router, &session, Some(PROMOTION_TOKEN), valid_body).await?;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    replica.cleanup().await;
    Ok(())
}

async fn assert_divergence_rejected(follower: &TestNode) -> Result<(), Box<dyn std::error::Error>> {
    let node = db::node_state(&follower.state.pool).await?;
    sqlx::query("UPDATE node_state SET cluster_id = $1")
        .bind(Uuid::new_v4())
        .execute(&follower.state.pool)
        .await?;
    assert!(replication::sync_once(&follower.state).await.is_err());

    sqlx::query("UPDATE node_state SET cluster_id = $1")
        .bind(node.cluster_id)
        .execute(&follower.state.pool)
        .await?;
    let original_hash = sqlx::query_scalar::<_, String>(
        "SELECT payload_hash FROM replication_events WHERE seq = 3",
    )
    .fetch_one(&follower.state.pool)
    .await?;
    sqlx::query("UPDATE replication_events SET payload_hash = $1 WHERE seq = 3")
        .bind("b".repeat(64))
        .execute(&follower.state.pool)
        .await?;
    assert!(replication::sync_once(&follower.state).await.is_err());

    sqlx::query("UPDATE replication_events SET payload_hash = $1 WHERE seq = 3")
        .bind(original_hash)
        .execute(&follower.state.pool)
        .await?;
    sqlx::query("UPDATE node_state SET applied_seq = 99, next_seq = 100")
        .execute(&follower.state.pool)
        .await?;
    assert!(replication::sync_once(&follower.state).await.is_err());
    Ok(())
}

#[tokio::test]
async fn primary_replica_backup_delete_and_manual_promotion()
-> Result<(), Box<dyn std::error::Error>> {
    let primary = TestNode::new(NodeRole::Primary, None).await?;
    let (primary_url, primary_server) = primary.serve().await?;
    let replica = TestNode::new(NodeRole::Replica, Some(primary_url.clone())).await?;
    let mut follower = TestNode::new(NodeRole::Replica, Some(primary_url)).await?;
    let primary_router = primary.router();
    let replica_router = replica.router();
    let primary_token = login(&primary_router).await?;

    let response = upload(
        &primary_router,
        &primary_token,
        "hello.txt",
        "hello primary",
    )
    .await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let file: FileEntry = json_body(response).await?;
    let unauthorized = request(
        &primary_router,
        "GET",
        "/internal/replication/changes?after=0",
        None,
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let replica_token = verify_replica(&primary, &replica, &file).await?;

    let second = upload(&primary_router, &primary_token, "second.txt", "second").await?;
    assert_eq!(second.status(), StatusCode::CREATED);
    let deleted = request(
        &primary_router,
        "DELETE",
        &format!("/api/v1/files/{}", file.id),
        Some(&primary_token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    replication::sync_once(&replica.state).await?;
    replication::sync_once(&replica.state).await?;
    assert_eq!(db::node_state(&replica.state.pool).await?.applied_seq, 3);
    let list = request(
        &replica_router,
        "GET",
        "/api/v1/files?limit=100",
        Some(&replica_token),
        Body::empty(),
        None,
    )
    .await?;
    let listed: FileListResponse = json_body(list).await?;
    assert_eq!(listed.files.len(), 1);
    assert_eq!(listed.files[0].name, "second.txt");
    replication::sync_once(&follower.state).await?;
    assert_eq!(db::node_state(&follower.state.pool).await?.applied_seq, 3);

    let (new_primary_url, new_primary_server) = replica.serve().await?;
    promote_replica(&replica, &replica_token).await?;
    let mut follower_config = test_config();
    follower_config.initial_role = NodeRole::Replica;
    follower_config.primary_url = Some(new_primary_url);
    follower_config.database_url = follower.state.config.database_url.clone();
    follower_config.data_dir = follower.state.config.data_dir.clone();
    follower.state.config = std::sync::Arc::new(follower_config);
    replication::sync_once(&follower.state).await?;
    assert_eq!(db::node_state(&follower.state.pool).await?.epoch, 2);
    assert_divergence_rejected(&follower).await?;

    primary_server.abort();
    new_primary_server.abort();
    primary.cleanup().await;
    replica.cleanup().await;
    follower.cleanup().await;
    Ok(())
}

#[tokio::test]
async fn validates_auth_and_input_errors() -> Result<(), Box<dyn std::error::Error>> {
    let primary = TestNode::new(NodeRole::Primary, None).await?;
    let router = primary.router();
    let bad_login = request(
        &router,
        "POST",
        "/api/v1/auth/login",
        None,
        Body::from(serde_json::json!({"username":"admin","password":"wrong"}).to_string()),
        Some("application/json"),
    )
    .await?;
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);
    let missing_session =
        request(&router, "GET", "/api/v1/files", None, Body::empty(), None).await?;
    assert_eq!(missing_session.status(), StatusCode::UNAUTHORIZED);
    let token = login(&router).await?;
    let invalid_limit = request(
        &router,
        "GET",
        "/api/v1/files?limit=0",
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(invalid_limit.status(), StatusCode::BAD_REQUEST);
    let invalid_cursor = request(
        &router,
        "GET",
        "/api/v1/files?cursor=bad!",
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(invalid_cursor.status(), StatusCode::BAD_REQUEST);
    let missing_file = request(
        &router,
        "GET",
        &format!("/api/v1/files/{}/content", Uuid::new_v4()),
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(missing_file.status(), StatusCode::NOT_FOUND);
    let missing_multipart = request(
        &router,
        "POST",
        "/api/v1/files",
        Some(&token),
        Body::empty(),
        Some("multipart/form-data; boundary=drive-boundary"),
    )
    .await?;
    assert_eq!(missing_multipart.status(), StatusCode::BAD_REQUEST);
    let long_mime_type = format!("application/{}", "a".repeat(290));
    let long_mime_body = format!(
        "--drive-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"mime.txt\"\r\nContent-Type: {long_mime_type}\r\n\r\ncontent\r\n--drive-boundary--\r\n"
    );
    let long_mime = request(
        &router,
        "POST",
        "/api/v1/files",
        Some(&token),
        Body::from(long_mime_body),
        Some("multipart/form-data; boundary=drive-boundary"),
    )
    .await?;
    assert_eq!(long_mime.status(), StatusCode::BAD_REQUEST);
    assert_no_payload_blobs(&primary).await?;
    primary.cleanup().await;
    Ok(())
}

#[tokio::test]
async fn rejects_corrupt_replication() -> Result<(), Box<dyn std::error::Error>> {
    let primary = TestNode::new(NodeRole::Primary, None).await?;
    let router = primary.router();
    let token = login(&router).await?;
    let (url, server) = primary.serve().await?;
    let uploaded = upload(&router, &token, "event.txt", "event").await?;
    let file: FileEntry = json_body(uploaded).await?;
    let replica = TestNode::new(NodeRole::Replica, Some(url)).await?;
    sqlx::query("UPDATE replication_events SET payload_hash = $1 WHERE seq = 1")
        .bind("b".repeat(64))
        .execute(&primary.state.pool)
        .await?;
    assert!(replication::sync_once(&replica.state).await.is_err());
    assert_eq!(db::node_state(&replica.state.pool).await?.applied_seq, 0);
    assert_no_payload_blobs(&replica).await?;

    let event = sqlx::query_as::<_, ReplicationEvent>("SELECT seq, event_type, file_id, payload, payload_hash, created_at FROM replication_events WHERE seq = 1")
        .fetch_one(&primary.state.pool)
        .await?;
    let restored = ReplicationEvent::upload(1, &file)?;
    sqlx::query("UPDATE replication_events SET payload_hash = $1 WHERE seq = 1")
        .bind(restored.payload_hash)
        .execute(&primary.state.pool)
        .await?;
    assert_eq!(event.seq, 1);
    let blob = primary
        .state
        .config
        .data_dir
        .join(&file.sha256[..2])
        .join(&file.sha256);
    tokio::fs::remove_file(blob).await?;
    assert!(replication::sync_once(&replica.state).await.is_err());
    assert_eq!(db::node_state(&replica.state.pool).await?.applied_seq, 0);
    assert_no_payload_blobs(&replica).await?;

    server.abort();
    primary.cleanup().await;
    replica.cleanup().await;
    Ok(())
}

#[tokio::test]
async fn enforces_upload_limit() -> Result<(), Box<dyn std::error::Error>> {
    let mut node = TestNode::new(NodeRole::Primary, None).await?;
    let mut config = test_config();
    config.data_dir = node.state.config.data_dir.clone();
    config.database_url = node.state.config.database_url.clone();
    config.max_upload_bytes = 4;
    node.state.config = std::sync::Arc::new(config);
    let token = login(&node.router()).await?;
    let response = upload(&node.router(), &token, "large.txt", "five!").await?;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_no_payload_blobs(&node).await?;
    node.cleanup().await;
    Ok(())
}

#[tokio::test]
async fn rejects_oversized_replication_response() -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let malicious = Router::new().route(
        "/internal/replication/changes",
        axum::routing::get(|| async { Body::from(vec![b'x'; 16 * 1024 * 1024 + 1]) }),
    );
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, malicious).await {
            tracing::debug!(%error, "malicious test server stopped");
        }
    });
    let replica = TestNode::new(
        NodeRole::Replica,
        Some(reqwest::Url::parse(&format!("http://{address}"))?),
    )
    .await?;
    assert!(replication::sync_once(&replica.state).await.is_err());
    assert_eq!(db::node_state(&replica.state.pool).await?.applied_seq, 0);
    server.abort();
    replica.cleanup().await;
    Ok(())
}

async fn create_session(
    router: &Router,
    token: &str,
    size: i64,
    expected_sha256: &str,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    request(
        router,
        "POST",
        "/api/v1/uploads",
        Some(token),
        Body::from(
            serde_json::json!({
                "filename": "big.bin",
                "mimeType": "application/octet-stream",
                "sizeBytes": size,
                "expectedSha256": expected_sha256,
            })
            .to_string(),
        ),
        Some("application/json"),
    )
    .await
}

async fn put_chunk(
    router: &Router,
    token: &str,
    upload_id: &str,
    offset: i64,
    content: &[u8],
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    let hash = hex::encode(Sha256::digest(content));
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/uploads/{upload_id}/chunks"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("x-chunk-offset", offset)
        .header("x-chunk-size", content.len())
        .header("x-chunk-sha256", hash)
        .body(Body::from(content.to_vec()))?;
    Ok(router.clone().oneshot(request).await?)
}

async fn complete_session(
    router: &Router,
    token: &str,
    upload_id: &str,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    request(
        router,
        "POST",
        &format!("/api/v1/uploads/{upload_id}/complete"),
        Some(token),
        Body::empty(),
        None,
    )
    .await
}

async fn range_request(
    router: &Router,
    token: Option<&str>,
    url: &str,
    range: &str,
) -> Result<Response<Body>, Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method("GET").uri(url);
    if !range.is_empty() {
        builder = builder.header("range", range);
    }
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    Ok(router.clone().oneshot(builder.body(Body::empty())?).await?)
}

async fn verify_download_features(
    router: &Router,
    file: &FileEntry,
    token: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let content_url = format!("/api/v1/files/{}/content", file.id);
    let partial = range_request(router, Some(token), &content_url, "bytes=0-4").await?;
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.headers()["content-range"], "bytes 0-4/8388609");
    assert_eq!(text_body(partial).await?, "*****");
    let suffix = range_request(router, Some(token), &content_url, "bytes=-3").await?;
    assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(text_body(suffix).await?, "***");
    let invalid = range_request(router, Some(token), &content_url, "bytes=99999999-").await?;
    assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(invalid.headers()["content-range"], "bytes */8388609");

    let ticket = request(
        router,
        "POST",
        &format!("/api/v1/files/{}/download-ticket", file.id),
        Some(token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(ticket.status(), StatusCode::OK);
    let ticket: serde_json::Value = json_body(ticket).await?;
    let download_url = ticket["downloadUrl"]
        .as_str()
        .ok_or("missing download URL")?;
    let ticket_id = ticket["ticketId"].as_str().ok_or("missing ticket ID")?;
    let ticket_range = range_request(router, None, download_url, "bytes=1-3").await?;
    assert_eq!(ticket_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(text_body(ticket_range).await?, "***");
    let wrong_file = range_request(
        router,
        None,
        &download_url.replacen(&file.id.to_string(), &Uuid::new_v4().to_string(), 1),
        "bytes=0-1",
    )
    .await?;
    assert_eq!(wrong_file.status(), StatusCode::UNAUTHORIZED);
    let revoked = request(
        router,
        "DELETE",
        &format!("/api/v1/download-tickets/{ticket_id}"),
        Some(token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let revoked_download = range_request(router, None, download_url, "bytes=0-1").await?;
    assert_eq!(revoked_download.status(), StatusCode::UNAUTHORIZED);

    let second_ticket = request(
        router,
        "POST",
        &format!("/api/v1/files/{}/download-ticket", file.id),
        Some(token),
        Body::empty(),
        None,
    )
    .await?;
    let second_ticket: serde_json::Value = json_body(second_ticket).await?;
    let second_url = second_ticket["downloadUrl"]
        .as_str()
        .ok_or("missing second URL")?;
    let logout = request(
        router,
        "POST",
        "/api/v1/auth/logout",
        Some(token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    let after_logout = range_request(router, None, second_url, "bytes=0-1").await?;
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);
    Ok(content_url)
}

#[tokio::test]
async fn chunked_upload_resume_range_ticket_and_replication()
-> Result<(), Box<dyn std::error::Error>> {
    let mut primary = TestNode::new(NodeRole::Primary, None).await?;
    let mut primary_config = test_config();
    primary_config.max_upload_bytes = 16 * 1024 * 1024;
    primary_config.database_url = primary.state.config.database_url.clone();
    primary_config.data_dir = primary.state.config.data_dir.clone();
    primary.state.config = std::sync::Arc::new(primary_config);
    let (primary_url, server) = primary.serve().await?;
    let replica = TestNode::new(NodeRole::Replica, Some(primary_url)).await?;
    let router = primary.router();
    let token = login(&router).await?;
    let chunk_size = usize::try_from(my_cloud_backend::uploads::CHUNK_SIZE_BYTES)?;
    let content = vec![42_u8; chunk_size + 1];
    let expected = hex::encode(Sha256::digest(&content));
    let created = create_session(&router, &token, i64::try_from(content.len())?, &expected).await?;
    let created_status = created.status();
    let created_body = text_body(created).await?;
    assert_eq!(created_status, StatusCode::CREATED, "{created_body}");
    let created: serde_json::Value = serde_json::from_str(&created_body)?;
    let upload_id = created["uploadId"].as_str().ok_or("missing upload ID")?;
    assert_eq!(db::node_state(&primary.state.pool).await?.applied_seq, 0);

    let second = put_chunk(
        &router,
        &token,
        upload_id,
        my_cloud_backend::uploads::CHUNK_SIZE_BYTES,
        &content[chunk_size..],
    )
    .await?;
    assert_eq!(second.status(), StatusCode::NO_CONTENT);
    let first = put_chunk(&router, &token, upload_id, 0, &content[..chunk_size]).await?;
    assert_eq!(first.status(), StatusCode::NO_CONTENT);
    let duplicate = put_chunk(&router, &token, upload_id, 0, &content[..chunk_size]).await?;
    assert_eq!(duplicate.status(), StatusCode::NO_CONTENT);
    let conflict = put_chunk(&router, &token, upload_id, 0, &vec![24_u8; chunk_size]).await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let completed = complete_session(&router, &token, upload_id).await?;
    assert_eq!(completed.status(), StatusCode::CREATED);
    let file: FileEntry = json_body(completed).await?;
    assert_eq!(file.sha256, expected);
    let completed_again = complete_session(&router, &token, upload_id).await?;
    assert_eq!(completed_again.status(), StatusCode::OK);
    let same_file: FileEntry = json_body(completed_again).await?;
    assert_eq!(same_file.id, file.id);
    assert_eq!(db::node_state(&primary.state.pool).await?.applied_seq, 1);

    let content_url = verify_download_features(&router, &file, &token).await?;

    let replica_token = login(&replica.router()).await?;
    let replica_session = create_session(
        &replica.router(),
        &replica_token,
        0,
        &hex::encode(Sha256::digest([])),
    )
    .await?;
    assert_eq!(replica_session.status(), StatusCode::FORBIDDEN);
    replication::sync_once(&replica.state).await?;
    let replica_download = range_request(
        &replica.router(),
        Some(&replica_token),
        &content_url,
        "bytes=0-4",
    )
    .await?;
    assert_eq!(replica_download.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(text_body(replica_download).await?, "*****");

    server.abort();
    primary.cleanup().await;
    replica.cleanup().await;
    Ok(())
}

#[tokio::test]
async fn chunked_upload_rejects_incomplete_bad_hash_and_expiry()
-> Result<(), Box<dyn std::error::Error>> {
    let primary = TestNode::new(NodeRole::Primary, None).await?;
    let router = primary.router();
    let token = login(&router).await?;
    let content = b"abcdef";
    let expected = hex::encode(Sha256::digest(content));
    let created = create_session(&router, &token, 6, &expected).await?;
    let created: serde_json::Value = json_body(created).await?;
    let upload_id = created["uploadId"].as_str().ok_or("missing upload ID")?;
    let incomplete = complete_session(&router, &token, upload_id).await?;
    assert_eq!(incomplete.status(), StatusCode::CONFLICT);
    assert_eq!(db::node_state(&primary.state.pool).await?.applied_seq, 0);

    let bad_chunk = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/uploads/{upload_id}/chunks"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-chunk-offset", 0)
        .header("x-chunk-size", content.len())
        .header("x-chunk-sha256", "a".repeat(64))
        .body(Body::from(content.as_slice()))?;
    let bad_chunk = router.clone().oneshot(bad_chunk).await?;
    assert_eq!(bad_chunk.status(), StatusCode::CONFLICT);
    let good = put_chunk(&router, &token, upload_id, 0, content).await?;
    assert_eq!(good.status(), StatusCode::NO_CONTENT);
    let completed = complete_session(&router, &token, upload_id).await?;
    assert_eq!(completed.status(), StatusCode::CREATED);

    let wrong_expected = create_session(&router, &token, 6, &"a".repeat(64)).await?;
    let wrong_expected: serde_json::Value = json_body(wrong_expected).await?;
    let wrong_id = wrong_expected["uploadId"]
        .as_str()
        .ok_or("missing wrong upload ID")?;
    let good = put_chunk(&router, &token, wrong_id, 0, content).await?;
    assert_eq!(good.status(), StatusCode::NO_CONTENT);
    let wrong = complete_session(&router, &token, wrong_id).await?;
    assert_eq!(wrong.status(), StatusCode::CONFLICT);
    assert_eq!(db::node_state(&primary.state.pool).await?.applied_seq, 1);

    let expiring = create_session(&router, &token, 0, &hex::encode(Sha256::digest([]))).await?;
    let expiring: serde_json::Value = json_body(expiring).await?;
    let expiring_id = expiring["uploadId"].as_str().ok_or("missing expiring ID")?;
    sqlx::query("UPDATE upload_sessions SET created_at = created_at - interval '2 hours', expires_at = now() - interval '1 hour' WHERE id = $1")
        .bind(Uuid::parse_str(expiring_id)?)
        .execute(&primary.state.pool)
        .await?;
    let expired = request(
        &router,
        "GET",
        &format!("/api/v1/uploads/{expiring_id}"),
        Some(&token),
        Body::empty(),
        None,
    )
    .await?;
    assert_eq!(expired.status(), StatusCode::GONE);
    my_cloud_backend::uploads::recover_uploads(&primary.state).await?;
    let empty = create_session(&router, &token, 0, &hex::encode(Sha256::digest([]))).await?;
    let empty: serde_json::Value = json_body(empty).await?;
    let empty_id = empty["uploadId"].as_str().ok_or("missing empty ID")?;
    let empty_complete = complete_session(&router, &token, empty_id).await?;
    assert_eq!(empty_complete.status(), StatusCode::CREATED);
    let empty_file: FileEntry = json_body(empty_complete).await?;
    let empty_range = range_request(
        &router,
        Some(&token),
        &format!("/api/v1/files/{}/content", empty_file.id),
        "bytes=0-0",
    )
    .await?;
    assert_eq!(empty_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let empty_full = range_request(
        &router,
        Some(&token),
        &format!("/api/v1/files/{}/content", empty_file.id),
        "",
    )
    .await?;
    assert_eq!(empty_full.status(), StatusCode::OK);
    assert_eq!(empty_full.headers()["content-length"], "0");

    primary.cleanup().await;
    Ok(())
}

fn test_config() -> Config {
    Config {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        database_url: SecretString::from("postgres://unused".to_owned()),
        data_dir: std::path::PathBuf::new(),
        web_dist: std::path::PathBuf::new(),
        admin_username: "admin".to_owned(),
        admin_password: SecretString::from(ADMIN_PASSWORD.to_owned()),
        replication_token: SecretString::from(REPLICATION_TOKEN.to_owned()),
        promotion_token: SecretString::from(PROMOTION_TOKEN.to_owned()),
        initial_role: NodeRole::Primary,
        primary_url: None,
        max_upload_bytes: 1024,
        session_ttl_hours: 1,
        replication_batch_size: 2,
        replication_poll_interval: Duration::from_millis(10),
    }
}
