use my_cloud_backend::{app, config::Config, replication, state::AppState};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "my_cloud_backend=info,tower_http=info".into()),
        )
        .json()
        .init();

    let config = Config::from_env()?;
    let address = config.bind_addr;
    let state = AppState::from_config(config).await?;
    let worker = replication::spawn_worker(state.clone());
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(address = %address, "server listening");
    axum::serve(listener, app::build(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    worker.abort();
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to listen for shutdown signal");
    }
}
