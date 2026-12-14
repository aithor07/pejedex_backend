//! Middleware de autenticación por token de dispositivo.
//!
//! Las peticiones protegidas deben traer `Authorization: Bearer <token>`.
//! El middleware calcula el hash SHA-256 del token, busca el dispositivo por
//! `token_hash` con `revoked = FALSE` y, si existe, actualiza `last_seen_at`
//! e inyecta su `DeviceId` en las extensiones de la petición.
//!
//! Todas las razones de rechazo (cabecera ausente, esquema distinto, token
//! mal formado, token desconocido o dispositivo revocado) devuelven el mismo
//! 401 uniforme `{ "error": "No autorizado" }`: no se distingue la causa para
//! no filtrar información. Si la base de datos falla no se puede validar, se
//! responde 500 (el token puede ser válido; el servidor no puede comprobarlo).

use axum::extract::Request;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sqlx::types::Uuid;

use crate::api::error::{internal_error, unauthorized};
use crate::auth::tokens::{TOKEN_HEX_LEN, hash_token};
use crate::state::AppState;

/// Identidad del dispositivo autenticado. El middleware la inyecta en las
/// extensiones de la petición; los handlers la recuperan con
/// `Extension<DeviceId>` (opcional, vía `Option<Extension<DeviceId>>`).
#[derive(Debug, Clone, Copy)]
pub struct DeviceId(pub Uuid);

/// Intervalo mínimo entre escrituras de `last_seen_at`. El middleware solo
/// escribe si la actividad previa es más antigua que este intervalo.
pub const LAST_SEEN_THROTTLE: &str = "5 minutes";

/// Extrae el token de la cabecera `Authorization: Bearer <token>`.
///
/// El esquema se compara sin distinguir mayúsculas (como pide HTTP); las
/// credenciales se devuelven tal cual — su validación de formato y su
/// contraste con la base de datos corresponden al middleware. Devuelve
/// `None` si la cabecera falta, tiene un esquema distinto, las credenciales
/// están vacías o no es UTF-8 válido.
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    Some(token)
}

/// Middleware que exige un token de dispositivo válido. Se aplica con
/// `route_layer` sobre las rutas protegidas (p. ej. `/api/dashboard`); el
/// resto de la API (health, registro) queda pública.
///
/// Flujo: cabecera → token → hash SHA-256 → búsqueda por `token_hash` con
/// `revoked = FALSE` → `last_seen_at = NOW()` → extensión `DeviceId`.
pub async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(token) = bearer_token(req.headers()) else {
        return unauthorized("No autorizado".to_string()).into_response();
    };

    // Un token válido siempre mide 64 caracteres hex (256 bits); cualquier
    // otra longitud es inválida de entrada y ni toca la base de datos.
    if token.len() != TOKEN_HEX_LEN {
        return unauthorized("No autorizado".to_string()).into_response();
    }

    let token_hash = hash_token(token);
    let device_id: Option<Uuid> = match sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM devices WHERE token_hash = $1 AND revoked = FALSE",
    )
    .bind(token_hash.to_vec())
    .fetch_optional(&state.db)
    .await
    {
        Ok(id) => id,
        Err(error) => {
            // Sin DB no se puede validar. Se responde 500 (no 401) para que
            // la app distinga "token inválido" de "servidor caído".
            tracing::error!("Error validando el token: {error}");
            return internal_error("No se pudo validar la autenticación".to_string())
                .into_response();
        }
    };

    let Some(device_id) = device_id else {
        // Token desconocido o dispositivo revocado: mismo 401 uniforme.
        return unauthorized("No autorizado".to_string()).into_response();
    };

    // Actualiza la última actividad como mucho una vez cada
    // `LAST_SEEN_THROTTLE`: escribir en cada petición autenticada supone un
    // UPDATE por usuario y minuto sin aportar precisión útil (la purga mide
    // inactividad en días). Un fallo aquí no invalida un token ya verificado:
    // se registra el aviso y se deja pasar la petición.
    if let Err(error) = sqlx::query(
        "UPDATE devices SET last_seen_at = NOW() \
         WHERE id = $1 \
           AND (last_seen_at IS NULL OR last_seen_at < NOW() - $2::interval)",
    )
    .bind(device_id)
    .bind(LAST_SEEN_THROTTLE)
    .execute(&state.db)
    .await
    {
        tracing::warn!("No se pudo actualizar last_seen_at: {error}");
    }

    req.extensions_mut().insert(DeviceId(device_id));
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Extension;
    use axum::http::{Method, Request, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use serial_test::serial;
    use tower::ServiceExt;

    use crate::auth::tokens::generate_token;

    /// Cabecera `Authorization` con un valor dado.
    fn headers_with_authorization(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, value.parse().unwrap());
        headers
    }

    // ----- bearer_token (unitario, sin DB) -----

    #[test]
    fn extrae_el_token_de_un_bearer_valido() {
        let token = "a".repeat(TOKEN_HEX_LEN);
        let headers = headers_with_authorization(&format!("Bearer {token}"));
        assert_eq!(bearer_token(&headers), Some(token.as_str()));
    }

    #[test]
    fn el_esquema_bearer_no_distingue_mayusculas() {
        for scheme in ["bearer", "BeArEr", "BEARER"] {
            let headers = headers_with_authorization(&format!("{scheme} token"));
            assert_eq!(bearer_token(&headers), Some("token"));
        }
    }

    #[test]
    fn sin_cabecera_authorization_no_hay_token() {
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn un_esquema_distinto_de_bearer_se_rechaza() {
        for value in ["Basic token", "Token abc", "bearer"] {
            assert_eq!(bearer_token(&headers_with_authorization(value)), None);
        }
    }

    #[test]
    fn credenciales_vacias_se_rechazan() {
        assert_eq!(bearer_token(&headers_with_authorization("Bearer ")), None);
    }

    #[test]
    fn cabecera_no_utf8_se_rechaza() {
        let mut headers = HeaderMap::new();
        // Byte no ASCII: to_str() falla.
        headers.insert(
            header::AUTHORIZATION,
            axum::http::HeaderValue::from_bytes(b"Bearer \xFF").unwrap(),
        );
        assert_eq!(bearer_token(&headers), None);
    }

    // ----- Middleware contra DB real (se omite sin DATABASE_URL) -----

    /// Pool de prueba contra la DB de desarrollo; `None` si no hay
    /// `DATABASE_URL` disponible (el test se omite en ese caso).
    async fn test_pool() -> Option<sqlx::PgPool> {
        let _ = dotenvy::from_filename(".env");
        let url = std::env::var("DATABASE_URL").ok()?;
        crate::database::connection::create_pool(&url).await.ok()
    }

    /// Router de prueba: ruta protegida con el middleware y handler stub que
    /// solo responde 200 si la extensión `DeviceId` llegó (prueba que el
    /// middleware la inyecta). No toca la DB ni fuentes externas.
    fn protected_app(state: AppState) -> Router {
        Router::new()
            .route(
                "/protected",
                get(|device: Option<Extension<DeviceId>>| async move {
                    match device {
                        Some(_) => StatusCode::OK,
                        None => StatusCode::INTERNAL_SERVER_ERROR,
                    }
                }),
            )
            .route_layer(middleware::from_fn_with_state(state, require_auth))
    }

    /// Lanza una petición GET a `/protected` con la cabecera dada y devuelve
    /// `(status, cuerpo como String)`.
    async fn call_protected(app: Router, authorization: Option<&str>) -> (StatusCode, String) {
        let mut builder = Request::builder().method(Method::GET).uri("/protected");
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let response = app
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Inserta un dispositivo con token conocido y `last_seen_at` hace una
    /// hora (para poder comprobar que el middleware lo actualiza).
    async fn insert_device(state: &AppState) -> (Uuid, String) {
        let device_id = Uuid::new_v4();
        let token = generate_token();
        sqlx::query(
            "INSERT INTO devices (id, platform, token_hash, last_seen_at, created_at) \
             VALUES ($1, 'ios', $2, NOW() - interval '1 hour', NOW())",
        )
        .bind(device_id)
        .bind(hash_token(&token).to_vec())
        .execute(&state.db)
        .await
        .expect("el dispositivo de prueba debe insertarse");
        (device_id, token)
    }

    async fn cleanup(pool: &sqlx::PgPool, device_id: Uuid) {
        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(device_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[serial]
    #[tokio::test]
    async fn un_token_valido_pasa_e_inyecta_el_device_id() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let (device_id, token) = insert_device(&state).await;

        let (status, _) = call_protected(
            protected_app(state.clone()),
            Some(&format!("Bearer {token}")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "un token válido debe pasar (y traer DeviceId)"
        );

        cleanup(&pool, device_id).await;
    }

    #[serial]
    #[tokio::test]
    async fn el_token_valido_actualiza_last_seen_at() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let (device_id, token) = insert_device(&state).await;

        let (status, _) = call_protected(
            protected_app(state.clone()),
            Some(&format!("Bearer {token}")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let last_seen: jiff_sqlx::Timestamp =
            sqlx::query_scalar("SELECT last_seen_at FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let age = jiff::Timestamp::now() - last_seen.to_jiff();
        assert!(
            age < jiff::SignedDuration::from_mins(1),
            "last_seen_at debe haberse actualizado (antigüedad: {age})"
        );

        cleanup(&pool, device_id).await;
    }

    #[serial]
    #[tokio::test]
    async fn no_reescribe_last_seen_dentro_de_la_ventana_de_throttle() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let device_id = Uuid::new_v4();
        let token = generate_token();
        let original = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(1);
        sqlx::query(
            "INSERT INTO devices (id, platform, token_hash, last_seen_at, created_at) \
             VALUES ($1, 'ios', $2, $3, NOW())",
        )
        .bind(device_id)
        .bind(hash_token(&token).to_vec())
        .bind(jiff_sqlx::Timestamp::from(original))
        .execute(&pool)
        .await
        .expect("el dispositivo de prueba debe insertarse");

        let (status, _) =
            call_protected(protected_app(state), Some(&format!("Bearer {token}"))).await;
        assert_eq!(status, StatusCode::OK);

        let last_seen: jiff_sqlx::Timestamp =
            sqlx::query_scalar("SELECT last_seen_at FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            last_seen.to_jiff().as_microsecond(),
            original.as_microsecond(),
            "dentro de la ventana de 5 minutos no debe haber escritura"
        );

        cleanup(&pool, device_id).await;
    }

    #[serial]
    #[tokio::test]
    async fn los_tokens_invalidos_reciben_401_uniforme() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let app = protected_app(state);

        // Cabecera ausente, esquema distinto, token corto y token de 64
        // caracteres que no existe en la DB: todos 401 con el mismo cuerpo.
        let cases: Vec<Option<String>> = vec![
            None,
            Some("Basic cualquier-cosa".to_string()),
            Some("Bearer corto".to_string()),
            Some(format!("Bearer {}", "0".repeat(TOKEN_HEX_LEN))),
        ];
        for authorization in cases {
            let (status, body) = call_protected(app.clone(), authorization.as_deref()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "caso: {authorization:?}");
            let json: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"].as_str().unwrap(), "No autorizado");
        }
    }

    #[serial]
    #[tokio::test]
    async fn un_dispositivo_revocado_recibe_401() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let state = AppState::new(pool.clone(), reqwest::Client::new());
        let (device_id, token) = insert_device(&state).await;

        // El token es válido pero el dispositivo está revocado: 401.
        sqlx::query("UPDATE devices SET revoked = TRUE WHERE id = $1")
            .bind(device_id)
            .execute(&pool)
            .await
            .unwrap();

        let (status, _) =
            call_protected(protected_app(state), Some(&format!("Bearer {token}"))).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "un dispositivo revocado debe rechazarse"
        );

        cleanup(&pool, device_id).await;
    }
}
