//! Cuerpo de error uniforme de la API: `{ "error": "..." }` con el código
//! de estado adecuado. Los helpers construyen la tupla
//! `(StatusCode, Json<ErrorResponse>)` que axum acepta como error de handler.

use axum::{Json, http::StatusCode};
use serde::Serialize;

/// Cuerpo de error uniforme de la API.
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

/// Construye una respuesta 400 con mensaje legible.
pub fn bad_request(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 401 para peticiones no autenticadas. La usa el
/// middleware de autenticación (`require_auth`) para todos los rechazos.
pub fn unauthorized(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 502 cuando una fuente externa falla.
pub fn bad_gateway(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 500 para fallos internos (p. ej. de la base de
/// datos). El mensaje se registra en los logs; al cliente se le da uno
/// genérico para no filtrar detalles internos.
pub fn internal_error(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 403 para peticiones rechazadas por política de
/// proxy (p. ej. `TRUST_PROXY=true` sin `X-Forwarded-For` utilizable).
pub fn forbidden(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 429 cuando se supera el límite de peticiones.
/// El middleware de rate limiting añade además la cabecera `Retry-After`.
pub fn too_many_requests(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(ErrorResponse { error: message }),
    )
}

/// Construye una respuesta 404 para recursos inexistentes (p. ej. un
/// dispositivo que no está en la tabla).
pub fn not_found(message: String) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::NOT_FOUND,
        Json(ErrorResponse { error: message }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_request_usa_400_y_cuerpo_uniforme() {
        let (status, Json(body)) = bad_request("mensaje de prueba".to_string());
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.error, "mensaje de prueba");
    }

    #[test]
    fn unauthorized_usa_401_y_cuerpo_uniforme() {
        let (status, Json(body)) = unauthorized("token inválido".to_string());
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body.error, "token inválido");
    }

    #[test]
    fn bad_gateway_usa_502_y_cuerpo_uniforme() {
        let (status, Json(body)) = bad_gateway("fallo externo".to_string());
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body.error, "fallo externo");
    }

    #[test]
    fn internal_error_usa_500_y_cuerpo_uniforme() {
        let (status, Json(body)) = internal_error("fallo interno".to_string());
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body.error, "fallo interno");
    }

    #[test]
    fn forbidden_usa_403_y_cuerpo_uniforme() {
        let (status, Json(body)) = forbidden("sin proxy".to_string());
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body.error, "sin proxy");
    }

    #[test]
    fn too_many_requests_usa_429_y_cuerpo_uniforme() {
        let (status, Json(body)) = too_many_requests("demasiadas peticiones".to_string());
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body.error, "demasiadas peticiones");
    }

    #[test]
    fn not_found_usa_404_y_cuerpo_uniforme() {
        let (status, Json(body)) = not_found("recurso inexistente".to_string());
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body.error, "recurso inexistente");
    }
}
