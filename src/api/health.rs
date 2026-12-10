use axum::Json;
use serde::Serialize;



/*
######################################
######################################
CHECKEO DE SALUD DE LA API
######################################
######################################
 */

 //Ruta health
 pub const HEALTH_ROUTE: &'static str  = "/health";

 //Formato de Respuesta serializado a JSON
#[derive(Serialize)]
 pub struct HealthResponse {
    status: String,
    service: String
 }


//Handler que se llama cuando vas a la ruta HEALTH_ROUTE"
pub async fn health() -> Json<HealthResponse> {
    return Json(HealthResponse{
        status: "ok".to_string(),
        service: "Pejedex API".to_string(),
    });

}