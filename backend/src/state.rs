use std::{sync::Arc, time::Duration};

use sqlx::PgPool;

use crate::{
    config::Config,
    db,
    error::AppResult,
    storage::{LocalStore, ObjectStore},
};

#[derive(Debug, Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub store: Arc<dyn ObjectStore>,
    pub http: reqwest::Client,
}

impl AppState {
    /// Connects dependencies and initializes persistent node state.
    ///
    /// # Errors
    /// Returns an error on database, migration, storage or HTTP client failures.
    pub async fn from_config(config: Config) -> AppResult<Self> {
        let config = Arc::new(config);
        let pool = db::connect(&config).await?;
        db::initialize(&pool, &config).await?;
        let store = Arc::new(LocalStore::new(config.data_dir.clone()).await?);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        let state = Self {
            pool,
            config,
            store,
            http,
        };
        crate::uploads::recover_uploads(&state).await?;
        Ok(state)
    }
}
