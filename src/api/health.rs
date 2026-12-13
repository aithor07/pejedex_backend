use std::time::{Duration, Instant};
use axum::{Json, extract::State};
use serde::Serialize;
use sqlx::query;
use crate::state::AppState;
use tokio::join;
use tokio::time::timeout;


/*
######################################
######################################
CHECKEO DE SALUD DE LA API
######################################
######################################
 */

 //Ruta health
 pub const HEALTH_ROUTE: &str  = "/health";
 //URL api OpenMeteo Forecast
pub const  OPENMETEO_F_URL: &str = "https://api.open-meteo.com/v1/forecast";
//URL api OpenMeteo Marine
pub const OPENMETEO_M_URL: &str = "https://marine-api.open-meteo.com/v1/marine";
//URL api Portus
pub const PORTUS_URL: &str = "https://portus.puertos.es/portussvr/api";
//URL api IHM (Instituto Hidrografico de la Marina)
pub const IHM_URL: &str = "https://ideihm.covam.es/api-ihm/getmarea";


 //Formato de Respuesta serializado a JSON
#[derive(Serialize)]
 pub struct HealthResponse {
    db_service: ServiceStatus,
    open_meteo_forecast: ServiceStatus,
    open_meteo_marine: ServiceStatus,
    portus: ServiceStatus,
    ihm_tide: ServiceStatus
 }


//Handler que se llama cuando vas a la ruta HEALTH_ROUTE"
pub async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    //Lanzar los 5 checks en paralelo: la latencia total es el maximo, no la suma
    let (db, forecast, marine, portus, ihm) = join!(
        check_db_service(&state),
        check_open_meteo_forecast(&state),
        check_open_meteo_marine(&state),
        check_portus(&state),
        check_ihm(&state),
    );

    //Agregar los resultados en el JSON de respuesta
    Json(HealthResponse {
        db_service: db,
        open_meteo_forecast: forecast,
        open_meteo_marine: marine,
        portus,
        ihm_tide: ihm,
    })
}
    

#[derive(Serialize)]
pub struct ServiceStatus {
    service: String,
    status: Status,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_code: Option<u16>


}
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Up,
    Down,
    Timeout
}

async fn check_db_service(app_state: &AppState) -> ServiceStatus {
    //Empezamos a contar el tiempo que tarda
    let start = Instant::now();
    //Intentar ejecutar query con un maximo de 3 segundos
    let result = timeout(Duration::from_secs(3), query("SELECT 1").execute(&app_state.db)).await;
    //Medir el tiempo que tardo la query en ejecutarse desde start
    let latency_ms = start.elapsed().as_millis() as u64;
    //Devolver un JSON para los tres casos posibles (ok, down o timeout )
    match result {
        Ok(Ok(_)) => ServiceStatus { service: "postgres".to_string(), status: Status::Up, message: "ok".to_string(), latency_ms: Some(latency_ms), http_code: None },
        Ok(Err(e)) => ServiceStatus { service: "postgres".to_string(), status: Status::Down, message: e.to_string(), latency_ms: Some(latency_ms), http_code: None },
        Err(_) => ServiceStatus { service: "postgres".to_string(), status: Status::Timeout, message: "timeout waiting for db".to_string(), latency_ms: Some(latency_ms), http_code: None }
    }
}


async fn check_open_meteo_forecast(app_state: &AppState) -> ServiceStatus {
    //Empezamos a contar el tiempo que tarda
    let start = Instant::now();

    //Construir la peticion
    let builder = app_state.client.get(OPENMETEO_F_URL).query(&[("latitude", "28.12"), ("longitude", "-15.43"), ("current", "temperature_2m")]).timeout(Duration::from_secs(5));


    //Enviar la peticion
    let result = builder.send().await;

    //Calcular el tiempo que tardo
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                ServiceStatus { service: "open-meteo-forecast".to_string(), status: Status::Up, message: "ok".to_string(), latency_ms: Some(latency_ms), http_code: Some(code) }
            } else {
                ServiceStatus { service: "open-meteo-forecast".to_string(), status: Status::Down, message: format!("HTTP {}", code), latency_ms: Some(latency_ms), http_code: Some(code) }
            }
        },
        Err(e) => {
            if e.is_timeout() {
                ServiceStatus { service: "open-meteo-forecast".to_string(), status: Status::Timeout, message: "timeout esperando la respuesta".to_string(), latency_ms: Some(latency_ms), http_code: None }
            } else {
                ServiceStatus { service: "open-meteo-forecast".to_string(), status: Status::Down, message: e.to_string(), latency_ms: Some(latency_ms), http_code: None }
            }
        }
    }
}


async fn check_open_meteo_marine(app_state: &AppState) -> ServiceStatus {
    //Empezamos a contar el tiempo que tarda
    let start = Instant::now();
    //Construir peticion
    let builder = app_state.client.get(OPENMETEO_M_URL).query(&[("latitude", "28.12"), ("longitude", "-15.43"), ("current", "wave_height")]).timeout(Duration::from_secs(5));
    //Enviar la peticion
    let result = builder.send().await;
    //Calcular el tiempo que tardo
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                ServiceStatus { service: "open-meteo-marine".to_string(), status: Status::Up, message: "ok".to_string(), latency_ms: Some(latency_ms), http_code: Some(code) }
            } else {
                ServiceStatus { service: "open-meteo-marine".to_string(), status: Status::Down, message: format!("HTTP {}", code), latency_ms: Some(latency_ms), http_code: Some(code) }
            }
        },
        Err(e) => {
            if e.is_timeout(){
                ServiceStatus { service: "open-meteo-marine".to_string(), status: Status::Timeout, message: "timeout esperando la respuesta".to_string(), latency_ms: Some(latency_ms), http_code: None }
            } else {
                ServiceStatus { service: "open-meteo-marine".to_string(), status: Status::Down, message: e.to_string(), latency_ms: Some(latency_ms), http_code: None }
            }
        }
    }
}


async fn check_portus(app_state: &AppState) -> ServiceStatus {
    //Empezamos a contar el tiempo que tarda
    let start = Instant::now();
    //Construir la peticion: el id de estacion (Las Palmas) va en la path, no en el query
    let builder = app_state.client
        .get(format!("{PORTUS_URL}/predData/portus/SEA_LEVEL/14210?locale=es"))
        .timeout(Duration::from_secs(5));

    //Enviar la peticion
    let result = builder.send().await;

    //Calcular el tiempo que tardo
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                ServiceStatus { service: "portus".to_string(), status: Status::Up, message: "ok".to_string(), latency_ms: Some(latency_ms), http_code: Some(code) }
            } else {
                ServiceStatus { service: "portus".to_string(), status: Status::Down, message: format!("HTTP {}", code), latency_ms: Some(latency_ms), http_code: Some(code) }
            }
        },
        Err(e) => {
            if e.is_timeout() {
                ServiceStatus { service: "portus".to_string(), status: Status::Timeout, message: "timeout esperando la respuesta".to_string(), latency_ms: Some(latency_ms), http_code: None }
            } else {
                ServiceStatus { service: "portus".to_string(), status: Status::Down, message: e.to_string(), latency_ms: Some(latency_ms), http_code: None }
            }
        }
    }
}

async fn check_ihm(app_state: &AppState) -> ServiceStatus {
    //Empezamos a contar el tiempo que tarda
    let start = Instant::now();
    //Mes actual en formato YYYYMM (ej: "202612")
    let current_month = chrono::Local::now().format("%Y%m").to_string();
    //Construir la peticion: id de puerto Las Palmas en la API del IHM
    let builder = app_state.client
        .get(IHM_URL)
        .query(&[
            ("request", "gettide"),
            ("id", "56"),
            ("format", "json"),
            ("month", current_month.as_str()),
        ])
        .timeout(Duration::from_secs(5));

    //Enviar la peticion
    let result = builder.send().await;

    //Calcular el tiempo que tardo
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                ServiceStatus { service: "ihm-tide".to_string(), status: Status::Up, message: "ok".to_string(), latency_ms: Some(latency_ms), http_code: Some(code) }
            } else {
                ServiceStatus { service: "ihm-tide".to_string(), status: Status::Down, message: format!("HTTP {}", code), latency_ms: Some(latency_ms), http_code: Some(code) }
            }
        },
        Err(e) => {
            if e.is_timeout() {
                ServiceStatus { service: "ihm-tide".to_string(), status: Status::Timeout, message: "timeout esperando la respuesta".to_string(), latency_ms: Some(latency_ms), http_code: None }
            } else {
                ServiceStatus { service: "ihm-tide".to_string(), status: Status::Down, message: e.to_string(), latency_ms: Some(latency_ms), http_code: None }
            }
        }
    }
}