use std::sync::Arc;

use reqwest::Client;
use sqlx::PgPool;

use crate::api::health::Readiness;
use crate::api::rate_limit::DashboardRateLimiter;
use crate::database::cache::DashboardCache;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub client: Client,
    /// Caché L1 en proceso del panel (por estación, día y celda geográfica).
    /// Evita leer y parsear el JSONB en cada petición y sirve de
    /// *single-flight* para que N peticiones simultáneas no golpeen las APIs
    /// externas a la vez.
    pub cache: Arc<DashboardCache>,
    /// Límite de peticiones por dispositivo sobre `/api/dashboard`.
    pub dashboard_limiter: Arc<DashboardRateLimiter>,
    /// Estado cacheado de `/health/ready`.
    pub readiness: Arc<Readiness>,
}

impl AppState {
    pub fn new(db: PgPool, client: Client) -> Self {
        Self {
            db,
            client,
            cache: Arc::new(DashboardCache::new()),
            dashboard_limiter: Arc::new(DashboardRateLimiter::new()),
            readiness: Arc::new(Readiness::new()),
        }
    }
}
