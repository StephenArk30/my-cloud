use axum::{
    Router,
    extract::Request,
    http::HeaderValue,
    middleware::Next,
    response::Response,
    routing::{get, post},
};
use tower_http::{
    catch_panic::CatchPanicLayer,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    services::{ServeDir, ServeFile},
    trace::TraceLayer,
};

use crate::{auth, downloads, files, node, replication, state::AppState, uploads};

pub fn build(state: AppState) -> Router {
    let max_upload_bytes = state.config.max_upload_bytes;
    let web_dist = state.config.web_dist.clone();
    let auth_routes = Router::new()
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/session", get(auth::session));
    let mut app = Router::new()
        .route("/health/live", get(node::live))
        .route("/health/ready", get(node::ready))
        .nest("/api/v1/auth", auth_routes)
        .nest("/api/v1/files", files::routes(max_upload_bytes))
        .nest("/api/v1/node", node::routes())
        .nest("/api/v1/uploads", uploads::routes())
        .route(
            "/api/v1/download-tickets/{ticketId}",
            axum::routing::delete(downloads::revoke_download_ticket),
        )
        .nest("/internal/replication", replication::routes())
        .with_state(state)
        .layer(axum::middleware::from_fn(security_headers))
        .layer(CatchPanicLayer::new())
        .layer(TraceLayer::new_for_http().make_span_with(request_span))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid));

    let index = web_dist.join("index.html");
    if index.is_file() {
        app =
            app.fallback_service(ServeDir::new(&web_dist).not_found_service(ServeFile::new(index)));
    } else {
        app = app.fallback_service(ServeDir::new(web_dist));
    }
    app
}

fn request_span(request: &Request) -> tracing::Span {
    tracing::info_span!(
        "http-request",
        method = %request.method(),
        path = request.uri().path()
    )
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

#[cfg(test)]
mod tests {
    use super::{Request, request_span};
    use crate::node;

    #[test]
    fn request_span_never_contains_query_secrets() -> Result<(), Box<dyn std::error::Error>> {
        let request = Request::builder()
            .uri("/api/v1/files/id/content?ticket=super-secret")
            .body(axum::body::Body::empty())?;
        let span = request_span(&request);
        let rendered = format!("{span:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(!rendered.contains("ticket="));
        Ok(())
    }

    #[tokio::test]
    async fn health_has_a_stable_payload() {
        let axum::Json(response) = node::live().await;
        assert_eq!(response.status, "ok");
    }
}
