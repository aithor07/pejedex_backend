mod api;
mod auth;
mod config;
mod database;
mod maintenance;
mod state;
mod stations;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Router, middleware, routing::get};
use tower_http::compression::CompressionLayer;
use tower_http::timeout::TimeoutLayer;

use api::dashboard::{DASHBOARD_ROUTE, dashboard};
use api::health::{HEALTH_ROUTE, READY_ROUTE, health, readiness};
use api::rate_limit::{RegisterRateLimiter, rate_limit_dashboard, rate_limit_register};
use api::register::{REGISTER_BODY_LIMIT, REGISTER_ROUTE, register};
use auth::admin::{ADMIN_REVOKE_ROUTE, AdminState, require_admin, revoke_device};
use auth::middleware::require_auth;
use config::config::Config;
use database::connection::create_pool;
use state::AppState;

/// Presupuesto máximo de una petición HTTP completa. Queda por debajo del
/// timeout de la app móvil y acota el peor caso del panel (mareas con
/// presupuesto propio de 3 s). Al superarse se responde 408.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

#[tokio::main]
async fn main() {
    // Suscriptor de trazas: `fmt::init()` aplica `EnvFilter::from_default_env()`
    // (feature `env-filter`), así que RUST_LOG funciona.
    tracing_subscriber::fmt::init();

    let config = Config::from_env().expect("Error cargando la configuración");

    let db = create_pool(&config.database_url)
        .await
        .expect("Error conectando con la base de datos");
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("Error aplicando las migraciones");

    let client = reqwest::Client::new();
    let state = AppState::new(db, client);

    // Limpieza periódica (huérfanos y caché caducada) fuera de la ruta de
    // las peticiones.
    tokio::spawn(maintenance::run(state.clone()));

    let rate_limiter = Arc::new(RegisterRateLimiter::new(config.trust_proxy));
    let dashboard_limiter = state.dashboard_limiter.clone();

    // Cada grupo lleva sus capas en un sub-router para que solo afecten a sus
    // rutas. El orden importa: la última `route_layer` añadida es la más
    // externa y se ejecuta primero; por eso el rate limit del panel se añade
    // antes que `require_auth` (que es quien inyecta `DeviceId`).
    let router = Router::new()
        .route(HEALTH_ROUTE, get(health))
        .route(READY_ROUTE, get(readiness))
        .merge(
            Router::new()
                .route(DASHBOARD_ROUTE, get(dashboard))
                .route_layer(middleware::from_fn_with_state(
                    dashboard_limiter,
                    rate_limit_dashboard,
                ))
                .route_layer(middleware::from_fn_with_state(state.clone(), require_auth)),
        )
        .merge(
            Router::new()
                .route(REGISTER_ROUTE, post(register))
                .layer(DefaultBodyLimit::max(REGISTER_BODY_LIMIT))
                .route_layer(middleware::from_fn_with_state(
                    rate_limiter,
                    rate_limit_register,
                )),
        );

    // Administración: solo se monta si ADMIN_TOKEN está definido. Sin token
    // la ruta no existe (404): nunca queda un endpoint de admin abierto.
    let admin_db = state.db.clone();
    let router = match config.admin_token.clone() {
        Some(token) => {
            let admin_state = AdminState {
                db: admin_db,
                token,
            };
            router.merge(
                Router::new()
                    .route(ADMIN_REVOKE_ROUTE, post(revoke_device))
                    .route_layer(middleware::from_fn_with_state(
                        admin_state.clone(),
                        require_admin,
                    ))
                    .with_state(admin_state),
            )
        }
        None => {
            tracing::error!("ADMIN_TOKEN no definido: el endpoint de administración no se monta");
            router
        }
    }
    .with_state(state)
    // Capas globales: presupuesto de petición y compresión de respuestas.
    // (`CompressionLayer` solo comprime si el cliente lo pide con
    // `Accept-Encoding`.)
    .layer(CompressionLayer::new())
    .layer(TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        REQUEST_TIMEOUT,
    ));

    let address = format!("{}:{}", config.server_host, config.server_port);
    let listener = tokio::net::TcpListener::bind(&address)
        .await
        .unwrap_or_else(|error| panic!("No se pudo escuchar en {address}: {error}"));

    tracing::info!(
        address = %address,
        trust_proxy = config.trust_proxy,
        "Servidor HTTP iniciado"
    );
    if !config.trust_proxy {
        tracing::info!(
            "TRUST_PROXY desactivado: se ignora X-Forwarded-For y el rate limit usa la IP \
             de la conexión"
        );
    }

    // `into_make_service_with_connect_info` inyecta la IP de la conexión en
    // cada petición; el rate limit la usa cuando no hay proxy de confianza.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .unwrap_or_else(|error| panic!("Error en el servidor HTTP: {error}"));
}

/// Espera a Ctrl+C o a `SIGTERM` (docker stop / systemd) para cerrar el
/// servidor sin cortar peticiones en vuelo.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("No se pudo instalar el manejador de Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("No se pudo instalar el manejador de SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("Señal de apagado recibida: cerrando el servidor");
}
