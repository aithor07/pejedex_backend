//! Endpoint de registro de dispositivos: `POST /api/register`.
//!
//! Cada instalación de la app genera un UUID estable y lo manda junto con su
//! plataforma. El backend genera un token de 256 bits (CSPRNG), almacena
//! únicamente su hash SHA-256 y entrega el token en claro **una única vez**,
//! en la respuesta; la app lo guarda en SecureStore.
//!
//! El registro es un *upsert* por `deviceId`: si el dispositivo se re-registra
//! (p. ej. tras perder el token), el token se rota. La bandera `revoked` NO
//! se resetea: un dispositivo revocado no puede re-matricularse por su
//! cuenta; permanece revocado (y bloqueado por el middleware) hasta que la
//! limpieza lo elimine por inactividad (>30 días sin actividad).
//!
//! La limpieza de dispositivos huérfanos no se ejecuta aquí: vive en la tarea
//! de mantenimiento (`src/maintenance.rs`), de modo que registrar nunca
//! dispara un barrido de tabla. Este handler solo hace el upsert.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::{Deserialize, Serialize};
use sqlx::types::Uuid;

use crate::api::error::{ErrorResponse, bad_request, internal_error};
use crate::auth::tokens::{generate_token, hash_token};
use crate::state::AppState;

/// Ruta del endpoint de registro.
pub const REGISTER_ROUTE: &str = "/api/register";

/// Tamaño máximo del cuerpo de `/api/register`. El contrato solo lleva dos
/// campos (`deviceId` y `platform`), así que 16 KB deja margen de sobra y
/// evita reservar megabytes por petición.
pub const REGISTER_BODY_LIMIT: usize = 16 * 1024;

/// Lista cerrada de plataformas aceptadas.
pub const PLATFORMS: [&str; 3] = ["ios", "android", "otro"];

/// Cuerpo de la petición de registro (camelCase, como la app).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterRequest {
    /// UUID estable generado por la instalación de la app.
    pub device_id: Option<String>,
    /// Plataforma del dispositivo: `ios`, `android` u `otro`.
    pub platform: Option<String>,
}

impl RegisterRequest {
    /// Valida el cuerpo: `deviceId` debe ser un UUID y `platform` debe estar
    /// en la lista cerrada. Devuelve `Err` con el motivo para un 400
    /// uniforme, o `(deviceId, platform)` normalizados.
    pub fn validate(&self) -> Result<(Uuid, String), String> {
        let raw_id = self
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "deviceId es obligatorio".to_string())?;
        let device_id = Uuid::parse_str(raw_id)
            .map_err(|_| format!("deviceId no es un UUID válido: '{raw_id}'"))?;

        // La plataforma se compara de forma estricta (lista cerrada, sin
        // trim): la app siempre envía el valor exacto.
        let platform = self
            .platform
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "platform es obligatorio".to_string())?;
        if !PLATFORMS.contains(&platform) {
            return Err(format!(
                "platform debe ser uno de: {}",
                PLATFORMS.join(", ")
            ));
        }

        Ok((device_id, platform.to_string()))
    }
}

/// Respuesta de registro: el token en claro, entregado una única vez.
#[derive(Debug, Serialize)]
pub struct RegisterResponse {
    pub token: String,
}

/// Borra los dispositivos huérfanos: los que llevan más de
/// `ORPHAN_MAX_AGE_DAYS` días sin actividad. Se usa `COALESCE(last_seen_at,
/// created_at)` para cubrir filas que nunca han sido vistas (el middleware no
/// las ha tocado). Devuelve cuántas filas se han borrado.
///
/// Solo purga por inactividad, NO por estar `revoked`: así un dispositivo
/// revocado que sigue registrándose conserva su fila (y sigue revocado,
/// bloqueado) y no puede re-matricularse; solo se limpia cuando deja de
/// llamar durante 30 días.
/// Handler de registro: valida el cuerpo, genera el token, calcula su hash,
/// hace upsert por `deviceId` (rotando el token si ya existía) y devuelve el
/// token. El token nunca se registra en los logs ni se almacena en claro.
///
/// La respuesta lleva `Cache-Control: no-store` para que ni el navegador ni
/// ningún proxy intermedio guarden el token en claro.
pub async fn register(
    State(state): State<AppState>,
    Json(body): Json<RegisterRequest>,
) -> Result<(HeaderMap, Json<RegisterResponse>), (StatusCode, Json<ErrorResponse>)> {
    let (device_id, platform) = body.validate().map_err(bad_request)?;

    // Token de 256 bits del CSPRNG; solo se guarda su hash SHA-256.
    let token = generate_token();
    let token_hash = hash_token(&token);

    // Upsert por deviceId: re-registro rota el token y actualiza plataforma
    // y última actividad. `revoked` se conserva a propósito (ver cabecera).
    let result = sqlx::query(
        r#"
        INSERT INTO devices (id, platform, token_hash, last_seen_at, created_at)
        VALUES ($1, $2, $3, NOW(), NOW())
        ON CONFLICT (id) DO UPDATE SET
            platform = EXCLUDED.platform,
            token_hash = EXCLUDED.token_hash,
            last_seen_at = NOW()
        "#,
    )
    .bind(device_id)
    .bind(platform)
    .bind(token_hash.to_vec())
    .execute(&state.db)
    .await;

    match result {
        Ok(_) => {
            // Sin deviceId ni token en el log (datos sensibles / RGPD).
            tracing::info!("Dispositivo registrado o re-registrado");

            let mut headers = HeaderMap::new();
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok((headers, Json(RegisterResponse { token })))
        }
        Err(error) => {
            tracing::error!("Error registrando dispositivo: {error}");
            Err(internal_error(
                "No se pudo registrar el dispositivo".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::tokens::TOKEN_HEX_LEN;
    use axum::http::StatusCode;
    use serial_test::serial;

    /// UUID de prueba válido (v4).
    fn sample_uuid() -> Uuid {
        Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap()
    }

    #[test]
    fn el_cuerpo_se_deserializa_en_camel_case() {
        let body: RegisterRequest = serde_json::from_str(
            r#"{"deviceId": "550e8400-e29b-41d4-a716-446655440000", "platform": "ios"}"#,
        )
        .expect("el cuerpo debe ser JSON válido");
        assert_eq!(
            body.device_id.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(body.platform.as_deref(), Some("ios"));
    }

    #[test]
    fn una_plataforma_valida_pasa_la_validacion() {
        for platform in PLATFORMS {
            let body = RegisterRequest {
                device_id: Some(sample_uuid().to_string()),
                platform: Some(platform.to_string()),
            };
            let (id, normalized) = body.validate().expect("plataforma válida");
            assert_eq!(id, sample_uuid());
            assert_eq!(normalized, platform);
        }
    }

    #[test]
    fn una_plataforma_fuera_de_la_lista_se_rechaza() {
        for platform in ["IOS", "Windows", "otro ", "", "ios "] {
            let body = RegisterRequest {
                device_id: Some(sample_uuid().to_string()),
                platform: Some(platform.to_string()),
            };
            let error = body.validate().unwrap_err();
            assert!(error.contains("platform"), "mensaje inesperado: {error}");
        }
    }

    #[test]
    fn una_plataforma_ausente_se_rechaza() {
        let body = RegisterRequest {
            device_id: Some(sample_uuid().to_string()),
            platform: None,
        };
        assert_eq!(body.validate().unwrap_err(), "platform es obligatorio");
    }

    #[test]
    fn un_device_id_que_no_es_uuid_se_rechaza() {
        for device_id in ["no-es-un-uuid", "", "   ", "550e8400"] {
            let body = RegisterRequest {
                device_id: Some(device_id.to_string()),
                platform: Some("android".to_string()),
            };
            let error = body.validate().unwrap_err();
            assert!(error.contains("deviceId"), "mensaje inesperado: {error}");
        }
    }

    #[test]
    fn un_device_id_ausente_se_rechaza() {
        let body = RegisterRequest {
            device_id: None,
            platform: Some("ios".to_string()),
        };
        assert_eq!(body.validate().unwrap_err(), "deviceId es obligatorio");
    }

    #[tokio::test]
    async fn un_cuerpo_mayor_de_16kb_se_rechaza_con_413() {
        use axum::Router;
        use axum::body::Body;
        use axum::extract::DefaultBodyLimit;
        use axum::http::Request;
        use axum::routing::post;
        use tower::ServiceExt;

        async fn stub(Json(_): Json<RegisterRequest>) -> StatusCode {
            StatusCode::OK
        }

        let app = Router::new()
            .route(REGISTER_ROUTE, post(stub))
            .layer(DefaultBodyLimit::max(REGISTER_BODY_LIMIT));
        let payload = format!(
            r#"{{"deviceId":"{}","platform":"ios"}}"#,
            "x".repeat(REGISTER_BODY_LIMIT)
        );
        let request = Request::builder()
            .method("POST")
            .uri(REGISTER_ROUTE)
            .header("content-type", "application/json")
            .body(Body::from(payload))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn la_respuesta_serializa_el_token() {
        let response = RegisterResponse {
            token: "a".repeat(TOKEN_HEX_LEN),
        };
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["token"].as_str().unwrap().len(), TOKEN_HEX_LEN);
    }

    /// Pool de prueba contra la DB de desarrollo; `None` si no hay
    /// `DATABASE_URL` disponible (el test se omite en ese caso).
    async fn test_pool() -> Option<sqlx::PgPool> {
        let _ = dotenvy::from_filename(".env");
        let url = std::env::var("DATABASE_URL").ok()?;
        crate::database::connection::create_pool(&url).await.ok()
    }

    /// Llama al handler directamente y devuelve el token si la respuesta es 200.
    async fn register_ok(state: &AppState, device_id: Uuid, platform: &str) -> String {
        let body = RegisterRequest {
            device_id: Some(device_id.to_string()),
            platform: Some(platform.to_string()),
        };
        match register(State(state.clone()), Json(body)).await {
            Ok((headers, Json(response))) => {
                assert_eq!(
                    headers.get(axum::http::header::CACHE_CONTROL).unwrap(),
                    "no-store",
                    "el token no debe cachearse"
                );
                response.token
            }
            Err((status, Json(error))) => {
                panic!("se esperaba 200, llegó {}: {}", status, error.error)
            }
        }
    }

    #[serial]
    #[tokio::test]
    async fn el_registro_inserta_el_dispositivo_con_el_hash_del_token() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let device_id = Uuid::new_v4();

        let token = register_ok(&state, device_id, "android").await;
        assert_eq!(token.len(), TOKEN_HEX_LEN);

        let row: (Vec<u8>, String, bool) =
            sqlx::query_as("SELECT token_hash, platform, revoked FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_one(&pool)
                .await
                .expect("el dispositivo debe existir tras el registro");

        assert_eq!(row.0, hash_token(&token).to_vec());
        assert_eq!(row.1, "android");
        assert!(!row.2);

        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(device_id)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[serial]
    #[tokio::test]
    async fn el_re_registro_rota_el_token_y_conserva_el_creado() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let device_id = Uuid::new_v4();

        let first = register_ok(&state, device_id, "ios").await;
        let created_at: jiff_sqlx::Timestamp =
            sqlx::query_scalar("SELECT created_at FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let created_at = created_at.to_jiff();

        let second = register_ok(&state, device_id, "android").await;
        assert_ne!(first, second, "el token debe rotar en el re-registro");

        let row: (Vec<u8>, String, jiff_sqlx::Timestamp) =
            sqlx::query_as("SELECT token_hash, platform, created_at FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(row.0, hash_token(&second).to_vec());
        assert_eq!(row.1, "android");
        assert_eq!(row.2.to_jiff(), created_at, "created_at no debe cambiar");

        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(device_id)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[serial]
    #[tokio::test]
    async fn el_re_registro_no_revive_un_dispositivo_revocado() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let device_id = Uuid::new_v4();

        register_ok(&state, device_id, "ios").await;
        sqlx::query("UPDATE devices SET revoked = TRUE WHERE id = $1")
            .bind(device_id)
            .execute(&pool)
            .await
            .unwrap();

        register_ok(&state, device_id, "ios").await;

        let revoked: bool = sqlx::query_scalar("SELECT revoked FROM devices WHERE id = $1")
            .bind(device_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(revoked, "un dispositivo revocado debe seguir revocado");

        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(device_id)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[serial]
    #[tokio::test]
    async fn un_cuerpo_invalido_devuelve_400_uniforme() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let body = RegisterRequest {
            device_id: Some("no-es-un-uuid".to_string()),
            platform: Some("ios".to_string()),
        };
        match register(State(state), Json(body)).await {
            Ok(_) => panic!("un deviceId inválido debe rechazarse"),
            Err((status, Json(error))) => {
                assert_eq!(status, StatusCode::BAD_REQUEST);
                assert!(error.error.contains("deviceId"));
            }
        }
    }
}
