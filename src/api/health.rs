//! Comprobaciones de salud de la API.
//!
//! Se separan dos responsabilidades:
//!
//! * `GET /health` (**liveness**): responde 200 sin tocar nada. Es lo que
//!   consultan los balanceadores para saber si el proceso está vivo.
//! * `GET /health/ready` (**readiness**): comprueba Postgres y las APIs
//!   externas, pero **cachea el resultado** durante `READINESS_TTL` y lo
//!   refresca en *single-flight*. Así una sonda agresiva (o un atacante)
//!   no puede convertir el endpoint en un amplificador de peticiones a
//!   nuestras fuentes ni agotar el pool de conexiones.
//!
//! Los mensajes al cliente son genéricos; el detalle de cada fallo queda en
//! los logs. Nunca se devuelve el texto de error de `reqwest`/`sqlx`.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use sqlx::query;
use tokio::join;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::api::time::local_date_iso;
use crate::state::AppState;

/// Ruta de liveness.
pub const HEALTH_ROUTE: &str = "/health";

/// Ruta de readiness (Resultado cacheado).
pub const READY_ROUTE: &str = "/health/ready";

// URL api OpenMeteo Forecast
pub const OPENMETEO_F_URL: &str = "https://api.open-meteo.com/v1/forecast";
// URL api OpenMeteo Marine
pub const OPENMETEO_M_URL: &str = "https://marine-api.open-meteo.com/v1/marine";
// URL api Portus
pub const PORTUS_URL: &str = "https://portus.puertos.es/portussvr/api";
// URL api IHM (Instituto Hidrografico de la Marina)
pub const IHM_URL: &str = "https://ideihm.covam.es/api-ihm/getmarea";

/// Tiempo que se reutiliza el resultado de readiness.
const READINESS_TTL: Duration = Duration::from_secs(45);

/// Timeout de la comprobación de base de datos.
const DB_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// Timeout de cada comprobación externa.
const UPSTREAM_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Respuesta de liveness.
#[derive(Serialize)]
pub struct LivenessResponse {
    pub status: &'static str,
    pub version: &'static str,
}

/// Respuesta de readiness: estado agregado y de cada dependencia.
#[derive(Clone, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub services: Vec<ServiceStatus>,
}

#[derive(Clone, Serialize)]
pub struct ServiceStatus {
    pub service: String,
    pub status: Status,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_code: Option<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Up,
    Down,
    Timeout,
}

impl Status {
    fn is_up(self) -> bool {
        matches!(self, Status::Up)
    }
}

/// Caché del resultado de readiness.
pub struct Readiness {
    ttl: Duration,
    cached: Mutex<Option<CachedReadiness>>,
}

struct CachedReadiness {
    at: Instant,
    status: StatusCode,
    body: HealthResponse,
}

impl Readiness {
    pub fn new() -> Self {
        Self {
            ttl: READINESS_TTL,
            cached: Mutex::new(None),
        }
    }

    /// Devuelve el resultado cacheado si sigue fresco o, si no, refresca las
    /// comprobaciones. El mutex se mantiene durante el refresco para que
    /// varias peticiones simultáneas no lancen varias rondas de comprobación.
    pub async fn get_or_refresh(&self, state: &AppState) -> (StatusCode, Json<HealthResponse>) {
        let mut cached = self.cached.lock().await;

        if let Some(entry) = cached
            .as_ref()
            .filter(|entry| entry.at.elapsed() < self.ttl)
        {
            return (entry.status, Json(entry.body.clone()));
        }

        let (healthy, body) = check_all(state).await;
        let status = if healthy {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        *cached = Some(CachedReadiness {
            at: Instant::now(),
            status,
            body: body.clone(),
        });

        (status, Json(body))
    }
}

impl Default for Readiness {
    fn default() -> Self {
        Self::new()
    }
}

/// Liveness: no hace ninguna comprobación externa ni toca la base de datos.
pub async fn health() -> Json<LivenessResponse> {
    Json(LivenessResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Readiness: estado de Postgres y de las APIs externas, cacheado.
pub async fn readiness(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    state.readiness.get_or_refresh(&state).await
}

/// Lanza las comprobaciones en paralelo y agrega el resultado.
async fn check_all(state: &AppState) -> (bool, HealthResponse) {
    let (db, forecast, marine, portus, ihm) = join!(
        check_db_service(state),
        check_open_meteo_forecast(state),
        check_open_meteo_marine(state),
        check_portus(state),
        check_ihm(state),
    );

    let services = vec![db, forecast, marine, portus, ihm];
    let healthy = services.iter().all(|service| service.status.is_up());

    (
        healthy,
        HealthResponse {
            status: if healthy { "ok" } else { "degraded" },
            services,
        },
    )
}

fn status_error(service: &str, message: &str) -> ServiceStatus {
    ServiceStatus {
        service: service.to_string(),
        status: Status::Down,
        message: message.to_string(),
        latency_ms: None,
        http_code: None,
    }
}

async fn check_db_service(state: &AppState) -> ServiceStatus {
    let start = Instant::now();
    let result = timeout(DB_CHECK_TIMEOUT, query("SELECT 1").execute(&state.db)).await;
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(Ok(_)) => ServiceStatus {
            service: "postgres".to_string(),
            status: Status::Up,
            message: "ok".to_string(),
            latency_ms: Some(latency_ms),
            http_code: None,
        },
        Ok(Err(error)) => {
            //El detalle solo va al log: al cliente no se le filtra el error
            //interno (host, usuario, esquema, etc.).
            tracing::warn!("Readiness: Postgres no responde: {error}");
            ServiceStatus {
                service: "postgres".to_string(),
                status: Status::Down,
                message: "no disponible".to_string(),
                latency_ms: Some(latency_ms),
                http_code: None,
            }
        }
        Err(_) => ServiceStatus {
            service: "postgres".to_string(),
            status: Status::Timeout,
            message: "tiempo de espera agotado".to_string(),
            latency_ms: Some(latency_ms),
            http_code: None,
        },
    }
}

/// Ejecuta una comprobación HTTP simple y normaliza el resultado.
async fn check_http(service: &str, request: reqwest::RequestBuilder) -> ServiceStatus {
    let start = Instant::now();
    let result = request.timeout(UPSTREAM_CHECK_TIMEOUT).send().await;
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(response) => {
            let code = response.status().as_u16();
            if response.status().is_success() {
                ServiceStatus {
                    service: service.to_string(),
                    status: Status::Up,
                    message: "ok".to_string(),
                    latency_ms: Some(latency_ms),
                    http_code: Some(code),
                }
            } else {
                tracing::warn!("Readiness: {service} respondió HTTP {code}");
                ServiceStatus {
                    service: service.to_string(),
                    status: Status::Down,
                    message: "respuesta no válida".to_string(),
                    latency_ms: Some(latency_ms),
                    http_code: Some(code),
                }
            }
        }
        Err(error) => {
            tracing::warn!("Readiness: fallo consultando {service}: {error}");
            if error.is_timeout() {
                ServiceStatus {
                    service: service.to_string(),
                    status: Status::Timeout,
                    message: "tiempo de espera agotado".to_string(),
                    latency_ms: Some(latency_ms),
                    http_code: None,
                }
            } else {
                status_error(service, "no disponible")
            }
        }
    }
}

async fn check_open_meteo_forecast(state: &AppState) -> ServiceStatus {
    check_http(
        "open-meteo-forecast",
        state.client.get(OPENMETEO_F_URL).query(&[
            ("latitude", "28.12"),
            ("longitude", "-15.43"),
            ("current", "temperature_2m"),
        ]),
    )
    .await
}

async fn check_open_meteo_marine(state: &AppState) -> ServiceStatus {
    check_http(
        "open-meteo-marine",
        state.client.get(OPENMETEO_M_URL).query(&[
            ("latitude", "28.12"),
            ("longitude", "-15.43"),
            ("current", "wave_height"),
        ]),
    )
    .await
}

async fn check_portus(state: &AppState) -> ServiceStatus {
    check_http(
        "portus",
        state.client.get(format!(
            "{PORTUS_URL}/predData/portus/SEA_LEVEL/14210?locale=es"
        )),
    )
    .await
}

async fn check_ihm(state: &AppState) -> ServiceStatus {
    let month = ihm_month_for(&local_date_iso(jiff::Timestamp::now()));
    check_http(
        "ihm-tide",
        state.client.get(IHM_URL).query(&[
            ("request", "gettide"),
            ("id", "56"),
            ("format", "json"),
            ("month", month.as_str()),
        ]),
    )
    .await
}

/// Mes `YYYYMM` que se pide a la IHM para una fecha local de Canarias
/// (`YYYY-MM-DD`). Usar la fecha canaria evita pedir el mes equivocado en los
/// cambios de mes cuando el servidor corre en UTC.
fn ihm_month_for(date_iso: &str) -> String {
    date_iso
        .get(0..7)
        .map(|year_month| year_month.replace('-', ""))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_mes_de_la_ihm_usa_la_fecha_local() {
        assert_eq!(ihm_month_for("2026-01-01"), "202601");
        assert_eq!(ihm_month_for("2026-12-31"), "202612");
        assert_eq!(ihm_month_for("basura"), "");
    }

    #[test]
    fn los_estados_se_serializan_en_minusculas() {
        assert_eq!(serde_json::to_string(&Status::Up).unwrap(), "\"up\"");
        assert_eq!(
            serde_json::to_string(&Status::Timeout).unwrap(),
            "\"timeout\""
        );
    }

    #[test]
    fn el_estado_agregado_depende_de_todos_los_servicios() {
        let up = ServiceStatus {
            service: "a".to_string(),
            status: Status::Up,
            message: "ok".to_string(),
            latency_ms: None,
            http_code: None,
        };
        let down = ServiceStatus {
            status: Status::Down,
            ..up.clone()
        };
        let body = HealthResponse {
            status: "degraded",
            services: vec![up.clone(), down],
        };
        assert!(!body.services.iter().all(|service| service.status.is_up()));

        let body = HealthResponse {
            status: "ok",
            services: vec![up],
        };
        assert!(body.services.iter().all(|service| service.status.is_up()));
    }
}
