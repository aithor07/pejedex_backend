use std::time::Duration;
use axum::{Json, extract::State, http::StatusCode};
use serde::Serialize;
use sqlx::query;
use crate::state::AppState;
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

 //Formato de Respuesta serializado a JSON
#[derive(Serialize)]
 pub struct HealthResponse {
    status: String,
    service: String
 }


//Handler que se llama cuando vas a la ruta HEALTH_ROUTE"
pub async fn health(State(state): State<AppState>) -> Result<Json<HealthResponse>, (StatusCode, Json<HealthResponse>)> {

    match timeout(Duration::from_secs(3), query("SELECT 1").execute(&state.db)).await{
        Ok(Ok(_)) => {
            Ok(Json(HealthResponse {
            status: "ok".to_string(),
            service: "PejeDex".to_string(),
        }))
        },
        Ok(Err(_)) => Err((StatusCode::SERVICE_UNAVAILABLE, Json(HealthResponse {
            status: "error".to_string(),
            service: "Pejedex".to_string()
        }))),
        Err(_) => Err((StatusCode::GATEWAY_TIMEOUT, Json(HealthResponse {
            status: "timeout".to_string(),
            service: "Pejedex".to_string()
        })))
    }


}