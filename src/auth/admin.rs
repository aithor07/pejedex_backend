//! Endpoint de administración: revocación de dispositivos.
//!
//! `POST /admin/revoke/{device_id}` marca un dispositivo como revocado
//! (`revoked = TRUE` en la BD); a partir de entonces el middleware de
//! autenticación (`require_auth`) rechaza sus peticiones con 401 y el
//! dispositivo no puede volver a usar el panel. La revocación es idempotente:
//! revocar dos veces devuelve 200 ambas.
//!
//! Protección: cabecera `Authorization: Bearer <ADMIN_TOKEN>`, donde
//! `ADMIN_TOKEN` es una variable de entorno del servidor (no es un token de
//! dispositivo: no se guarda hasheado en la BD, es configuración del
//! servidor). La comparación se hace en tiempo constante para no filtrar
//! información por timing. Si `ADMIN_TOKEN` no está definido, la ruta no se
//! monta (cualquier llamada → 404): nunca queda un endpoint de
//! administración abierto por descuido.
//!
//! Si el dispositivo no existe se responde 404 uniforme: el admin aporta el
//! UUID, así que el 404 le resulta útil, y a un externo nunca le llega
//! porque el middleware rechaza antes de alcanzar al handler.

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sqlx::PgPool;
use sqlx::types::Uuid;

use crate::api::error::{ErrorResponse, internal_error, not_found, unauthorized};
use crate::auth::middleware::bearer_token;

/// Ruta de revocación: POST con el UUID del dispositivo en el path.
pub const ADMIN_REVOKE_ROUTE: &str = "/admin/revoke/{device_id}";

/// Estado del sub-router de administración: la BD y el token de admin.
/// Separado de `AppState` para que el token de admin solo exista donde se
/// usa (las rutas generales ni siquiera lo ven).
#[derive(Clone)]
pub struct AdminState {
    pub db: PgPool,
    pub token: String,
}

/// Comparación en tiempo constante: recorre todos los bytes acumulando las
/// diferencias (OR de XOR), de modo que el tiempo empleado no revela en qué
/// posición difieren dos valores — mitiga ataques de timing contra el token.
/// Las longitudes distintas se rechazan de entrada (la longitud del token no
/// es un secreto).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Middleware que exige el token de administración. Se aplica con
/// `route_layer` sobre las rutas `/admin/*`. Todos los rechazos (cabecera
/// ausente, esquema distinto, token incorrecto) devuelven el mismo 401
/// uniforme `{ "error": "No autorizado" }`.
pub async fn require_admin(State(state): State<AdminState>, req: Request, next: Next) -> Response {
    let Some(token) = bearer_token(req.headers()) else {
        return unauthorized("No autorizado".to_string()).into_response();
    };

    if !constant_time_eq(token.as_bytes(), state.token.as_bytes()) {
        return unauthorized("No autorizado".to_string()).into_response();
    }

    next.run(req).await
}

/// Respuesta de revocación exitosa.
#[derive(Serialize)]
pub struct RevokeResponse {
    pub status: String,
}

/// Handler de revocación: marca `revoked = TRUE` sobre el dispositivo.
///
/// - Dispositivo inexistente → 404 uniforme.
/// - Ya revocado → 200 igualmente (idempotente).
/// - Fallo de BD → 500 con el detalle en los logs.
pub async fn revoke_device(
    State(state): State<AdminState>,
    Path(device_id): Path<Uuid>,
) -> Result<Json<RevokeResponse>, (StatusCode, Json<ErrorResponse>)> {
    let result = sqlx::query("UPDATE devices SET revoked = TRUE WHERE id = $1")
        .bind(device_id)
        .execute(&state.db)
        .await;

    match result {
        Ok(row) if row.rows_affected() == 0 => {
            Err(not_found("Dispositivo no encontrado".to_string()))
        }
        Ok(_) => {
            // Sin deviceId en el log (identificador del dispositivo).
            tracing::info!("Dispositivo revocado");
            Ok(Json(RevokeResponse {
                status: "revoked".to_string(),
            }))
        }
        Err(error) => {
            tracing::error!("Error revocando dispositivo: {error}");
            Err(internal_error(
                "No se pudo revocar el dispositivo".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use axum::middleware;
    use axum::routing::post;
    use serial_test::serial;
    use tower::ServiceExt;

    use crate::auth::tokens::{generate_token, hash_token};

    const ADMIN_TOKEN_TEST: &str = "token-admin-de-prueba";

    // ----- constant_time_eq (unitario, sin DB) -----

    #[test]
    fn compara_iguales() {
        assert!(constant_time_eq(b"token-secreto", b"token-secreto"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn rechaza_distintos() {
        assert!(!constant_time_eq(b"token-secreto", b"token-secreta"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    // ----- Rechazo de autenticación (sin DB: el middleware corta antes) -----

    /// AdminState con pool perezoso: `connect_lazy` no abre conexión alguna
    /// y los rechazos del middleware ocurren antes de cualquier query, así
    /// que estos tests no necesitan una DB real.
    fn lazy_admin_state(token: &str) -> AdminState {
        AdminState {
            db: sqlx::PgPool::connect_lazy("postgres://user:pass@localhost/pejedex").unwrap(),
            token: token.to_string(),
        }
    }

    /// Router de prueba con el middleware y el handler reales.
    fn admin_app(admin_state: AdminState) -> Router {
        Router::new()
            .route(ADMIN_REVOKE_ROUTE, post(revoke_device))
            .route_layer(middleware::from_fn_with_state(
                admin_state.clone(),
                require_admin,
            ))
            .with_state(admin_state)
    }

    /// Lanza POST /admin/revoke/{device_id} con la cabecera dada y devuelve
    /// `(status, cuerpo como String)`.
    async fn call_revoke(
        app: Router,
        authorization: Option<&str>,
        device_id: Uuid,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(format!("/admin/revoke/{device_id}"));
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

    #[tokio::test]
    async fn sin_token_o_token_incorrecto_recibe_401_uniforme() {
        let app = admin_app(lazy_admin_state(ADMIN_TOKEN_TEST));
        let device_id = Uuid::new_v4();
        let cases: Vec<Option<String>> = vec![
            None,
            Some("Basic cualquier-cosa".to_string()),
            Some("Bearer token-admin-equocado".to_string()),
        ];
        for authorization in cases {
            let (status, body) =
                call_revoke(app.clone(), authorization.as_deref(), device_id).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "caso: {authorization:?}");
            let json: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"].as_str().unwrap(), "No autorizado");
        }
    }

    // ----- Integración con DB real (se omite sin DATABASE_URL) -----

    /// Pool de prueba contra la DB de desarrollo; `None` si no hay
    /// `DATABASE_URL` disponible (el test se omite en ese caso).
    async fn test_pool() -> Option<sqlx::PgPool> {
        let _ = dotenvy::from_filename(".env");
        let url = std::env::var("DATABASE_URL").ok()?;
        crate::database::connection::create_pool(&url).await.ok()
    }

    /// Inserta un dispositivo con token conocido; devuelve el token en claro.
    async fn insert_device(pool: &sqlx::PgPool, device_id: Uuid) -> String {
        let token = generate_token();
        sqlx::query(
            "INSERT INTO devices (id, platform, token_hash, last_seen_at, created_at) \
             VALUES ($1, 'ios', $2, NOW(), NOW())",
        )
        .bind(device_id)
        .bind(hash_token(&token).to_vec())
        .execute(pool)
        .await
        .expect("el dispositivo de prueba debe insertarse");
        token
    }

    /// Elimina las filas de prueba usadas por un test.
    async fn cleanup(pool: &sqlx::PgPool, device_id: Uuid) {
        sqlx::query("DELETE FROM devices WHERE id = $1")
            .bind(device_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[serial]
    #[tokio::test]
    async fn revoca_un_dispositivo_existente() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let device_id = Uuid::new_v4();
        insert_device(&pool, device_id).await;

        let app = admin_app(AdminState {
            db: pool.clone(),
            token: ADMIN_TOKEN_TEST.to_string(),
        });
        let (status, body) =
            call_revoke(app, Some(&format!("Bearer {ADMIN_TOKEN_TEST}")), device_id).await;
        assert_eq!(status, StatusCode::OK);
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["status"].as_str().unwrap(), "revoked");

        let revoked: bool = sqlx::query_scalar("SELECT revoked FROM devices WHERE id = $1")
            .bind(device_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(revoked, "el dispositivo debe quedar revocado");

        cleanup(&pool, device_id).await;
    }

    #[serial]
    #[tokio::test]
    async fn revocar_un_dispositivo_inexistente_devuelve_404() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let app = admin_app(AdminState {
            db: pool.clone(),
            token: ADMIN_TOKEN_TEST.to_string(),
        });
        let (status, body) = call_revoke(
            app,
            Some(&format!("Bearer {ADMIN_TOKEN_TEST}")),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["error"].as_str().unwrap(), "Dispositivo no encontrado");
    }

    #[serial]
    #[tokio::test]
    async fn revocar_es_idempotente() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let device_id = Uuid::new_v4();
        insert_device(&pool, device_id).await;

        let app = admin_app(AdminState {
            db: pool.clone(),
            token: ADMIN_TOKEN_TEST.to_string(),
        });
        let auth = format!("Bearer {ADMIN_TOKEN_TEST}");
        let (first, _) = call_revoke(app.clone(), Some(&auth), device_id).await;
        let (second, _) = call_revoke(app, Some(&auth), device_id).await;
        assert_eq!(first, StatusCode::OK);
        assert_eq!(
            second,
            StatusCode::OK,
            "revocar dos veces debe seguir devolviendo 200"
        );

        cleanup(&pool, device_id).await;
    }

    #[serial]
    #[tokio::test]
    async fn un_token_de_dispositivo_no_funciona_como_admin() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let device_id = Uuid::new_v4();
        let device_token = insert_device(&pool, device_id).await;

        // El token del dispositivo es válido para /api/dashboard pero NO para
        // /admin: debe recibir 401.
        let app = admin_app(AdminState {
            db: pool.clone(),
            token: ADMIN_TOKEN_TEST.to_string(),
        });
        let (status, _) =
            call_revoke(app, Some(&format!("Bearer {device_token}")), device_id).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        cleanup(&pool, device_id).await;
    }
}
