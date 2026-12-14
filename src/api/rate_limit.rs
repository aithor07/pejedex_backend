//! Rate limiting de `/api/register` y `/api/dashboard`.
//!
//! * **Registro**: 1 petición por minuto y por IP, sin ráfaga.
//! * **Panel**: 30 peticiones por minuto y por dispositivo autenticado, para
//!   que un único token no pueda agotar la cuota de las APIs externas.
//!
//! La IP del cliente se obtiene de la última entrada de `X-Forwarded-For`
//! **solo si `TRUST_PROXY=true`** (hay un proxy de confianza delante). Sin esa
//! bandera la cabecera se ignora y se usa la IP de la conexión: exponer el
//! puerto directamente ya no permite falsificar la cabecera para evadir el
//! límite. Con `TRUST_PROXY=true` y sin cabecera válida se responde 403 (fallo
//! cerrado) en lugar de caer a una cubeta compartida.
//!
//! Las claves se canonicalizan a `IpAddr` (las variantes textuales de IPv6 y
//! las direcciones IPv4 mapeadas comparten cubeta) y la purga de entradas
//! caducadas se hace como mucho una vez por ventana, no en cada petición.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::api::error::{forbidden, internal_error, too_many_requests};
use crate::auth::middleware::DeviceId;

/// Cabecera `X-Forwarded-For`: no es un estándar IANA, así que el crate `http`
/// no trae constante para ella; se define a mano.
const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// Ventana estricta del registro: 1 petición por minuto por IP.
pub const REGISTER_WINDOW: Duration = Duration::from_secs(60);

/// Ventana del panel: 60 segundos.
pub const DASHBOARD_WINDOW: Duration = Duration::from_secs(60);

/// Peticiones de panel permitidas por dispositivo y ventana.
pub const DASHBOARD_MAX_REQUESTS: u32 = 30;

/// Clave usada cuando no hay `ConnectInfo` ni proxy de confianza. Todas las
/// peticiones sin identificar comparten cubeta (limitar de más es seguro;
/// dejar el endpoint sin límite, no).
const UNKNOWN_KEY: &str = "unknown";

/// Canonicaliza una IP: las IPv4 mapeadas en IPv6 pasan a IPv4 y la
/// representación textual de IPv6 queda normalizada, de modo que la misma
/// dirección no genera cubetas distintas.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        IpAddr::V4(_) => ip,
    }
}

/// Rate limiter en memoria: último instante aceptado por clave.
#[derive(Debug)]
pub struct RegisterRateLimiter {
    state: Mutex<RegisterState>,
    window: Duration,
    /// Si es `true`, la IP se toma de `X-Forwarded-For` (hay proxy delante).
    trust_proxy: bool,
}

#[derive(Debug)]
struct RegisterState {
    last_allowed: HashMap<String, Instant>,
    next_prune: Instant,
}

impl RegisterRateLimiter {
    /// Limiter de producción: ventana de 1 minuto y confianza de proxy
    /// configurada por entorno.
    pub fn new(trust_proxy: bool) -> Self {
        Self::with_options(REGISTER_WINDOW, trust_proxy)
    }

    /// Limiter con ventana y confianza de proxy personalizadas (tests).
    pub fn with_options(window: Duration, trust_proxy: bool) -> Self {
        Self {
            state: Mutex::new(RegisterState {
                last_allowed: HashMap::new(),
                next_prune: Instant::now() + window,
            }),
            window,
            trust_proxy,
        }
    }

    /// Comprueba si `key` puede pedir ahora. Si se permite, registra el
    /// instante; si no, devuelve el tiempo restante de la ventana. Las
    /// entradas caducadas se purgan como mucho una vez por ventana (coste
    /// amortizado O(1) por petición en lugar de O(n)).
    ///
    /// El cooldown cuenta desde la última petición **aceptada**: un cliente
    /// que insiste no alarga su propio castigo, solo espera la ventana.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        let now = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if now >= state.next_prune {
            state
                .last_allowed
                .retain(|_, last| now.duration_since(*last) < self.window);
            state.next_prune = now + self.window;
        }

        match state.last_allowed.get(key).copied() {
            Some(last) => {
                let elapsed = now.duration_since(last);
                if elapsed >= self.window {
                    //Entrada caducada que aún no se ha purgado: se reutiliza.
                    state.last_allowed.insert(key.to_string(), now);
                    Ok(())
                } else {
                    Err(self.window - elapsed)
                }
            }
            None => {
                state.last_allowed.insert(key.to_string(), now);
                Ok(())
            }
        }
    }

    /// Número de claves rastreadas (solo tests).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_allowed
            .len()
    }
}

/// Determina la clave del cliente para el rate limiting.
///
/// * `trust_proxy = false`: se ignora `X-Forwarded-For` y se usa la IP de la
///   conexión.
/// * `trust_proxy = true`: se usa la entrada derecha de `X-Forwarded-For` (la
///   que añadió nuestro proxy). Sin cabecera válida se devuelve `Err` para que
///   el middleware responda 403 en vez de aceptar la petición.
pub fn client_key(req: &Request, trust_proxy: bool) -> Result<String, ()> {
    if trust_proxy {
        let raw = req
            .headers()
            .get(X_FORWARDED_FOR)
            .ok_or(())?
            .to_str()
            .map_err(|_| ())?;

        //Se recorre de derecha a izquierda: la derecha es la que añadió
        //nuestro proxy; la izquierda podría venir manipulada por el cliente.
        for entry in raw.split(',').rev() {
            if let Ok(ip) = entry.trim().parse::<IpAddr>() {
                return Ok(canonical_ip(ip).to_string());
            }
        }
        return Err(());
    }

    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        return Ok(canonical_ip(addr.ip()).to_string());
    }
    tracing::warn!("No se pudo determinar la IP del cliente para el rate limit");
    Ok(UNKNOWN_KEY.to_string())
}

/// Middleware que aplica el límite estricto a la ruta de registro.
pub async fn rate_limit_register(
    State(limiter): State<Arc<RegisterRateLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    let key = match client_key(&req, limiter.trust_proxy) {
        Ok(key) => key,
        Err(()) => {
            //Con proxy de confianza, una petición sin X-Forwarded-For válida
            //no viene del proxy: se rechaza en lugar de inventar una cubeta.
            return forbidden("Origen de la petición no permitido".to_string()).into_response();
        }
    };

    match limiter.check(&key) {
        Ok(()) => next.run(req).await,
        Err(remaining) => too_many_requests_response(remaining),
    }
}

fn too_many_requests_response(remaining: Duration) -> Response {
    // Retry-After en segundos enteros, redondeado hacia arriba.
    let secs = remaining.as_millis().div_ceil(1000);
    let (status, Json(error)) = too_many_requests(format!(
        "Demasiadas peticiones; inténtalo de nuevo en {secs}s"
    ));
    let mut response = (status, Json(error)).into_response();
    if let Ok(value) = HeaderValue::from_str(&secs.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// Cubeta de un dispositivo en la ventana actual.
#[derive(Debug)]
struct DeviceBucket {
    window_start: Instant,
    count: u32,
}

/// Rate limiter por dispositivo del panel.
#[derive(Debug)]
pub struct DashboardRateLimiter {
    state: Mutex<DashboardState>,
    window: Duration,
    max_requests: u32,
    checks: AtomicU64,
}

#[derive(Debug)]
struct DashboardState {
    buckets: HashMap<Uuid, DeviceBucket>,
    next_prune: Instant,
}

impl DashboardRateLimiter {
    pub fn new() -> Self {
        Self::with_options(DASHBOARD_WINDOW, DASHBOARD_MAX_REQUESTS)
    }

    pub fn with_options(window: Duration, max_requests: u32) -> Self {
        Self {
            state: Mutex::new(DashboardState {
                buckets: HashMap::new(),
                next_prune: Instant::now() + window,
            }),
            window,
            max_requests,
            checks: AtomicU64::new(0),
        }
    }

    /// Registra una petición del dispositivo y devuelve `Err` con el tiempo
    /// restante si supera el límite.
    pub fn check(&self, device: Uuid) -> Result<(), Duration> {
        let now = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if now >= state.next_prune {
            state
                .buckets
                .retain(|_, bucket| now.duration_since(bucket.window_start) < self.window);
            state.next_prune = now + self.window;
        }

        self.checks.fetch_add(1, Ordering::Relaxed);

        match state.buckets.get_mut(&device) {
            Some(bucket) => {
                let elapsed = now.duration_since(bucket.window_start);
                if elapsed >= self.window {
                    *bucket = DeviceBucket {
                        window_start: now,
                        count: 1,
                    };
                    Ok(())
                } else if bucket.count < self.max_requests {
                    bucket.count += 1;
                    Ok(())
                } else {
                    Err(self.window - elapsed)
                }
            }
            None => {
                state.buckets.insert(
                    device,
                    DeviceBucket {
                        window_start: now,
                        count: 1,
                    },
                );
                Ok(())
            }
        }
    }
}

impl Default for DashboardRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Middleware del límite por dispositivo. Debe montarse **debajo** de
/// `require_auth`, que es quien inyecta `DeviceId`.
pub async fn rate_limit_dashboard(
    State(limiter): State<Arc<DashboardRateLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(device) = req.extensions().get::<DeviceId>().copied() else {
        //No debería ocurrir si el orden de capas es correcto; se rechaza en
        //vez de dejar pasar sin límite.
        return internal_error("No autorizado".to_string()).into_response();
    };

    match limiter.check(device.0) {
        Ok(()) => next.run(req).await,
        Err(remaining) => {
            tracing::warn!("Límite de panel alcanzado para un dispositivo");
            too_many_requests_response(remaining)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::middleware;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    /// Petición de prueba con `X-Forwarded-For` y conexión conocidas.
    fn request_with_xff(xff: &str, peer: [u8; 4]) -> Request<Body> {
        let mut req = Request::builder()
            .header(X_FORWARDED_FOR, xff)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((peer, 4321))));
        req
    }

    #[test]
    fn la_primera_peticion_se_permite() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_secs(60), false);
        assert!(limiter.check("1.2.3.4").is_ok());
    }

    #[test]
    fn la_segunda_dentro_de_la_ventana_se_rechaza() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_secs(60), false);
        assert!(limiter.check("1.2.3.4").is_ok());
        match limiter.check("1.2.3.4") {
            Ok(()) => panic!("la segunda petición debe rechazarse"),
            Err(remaining) => {
                assert!(remaining <= Duration::from_secs(60));
                assert!(remaining > Duration::ZERO);
            }
        }
    }

    #[test]
    fn las_entradas_rechazadas_no_alargan_la_ventana() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_millis(60), false);
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_err());
        std::thread::sleep(Duration::from_millis(70));
        assert!(limiter.check("1.2.3.4").is_ok());
    }

    #[test]
    fn claves_distintas_son_independientes() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_secs(60), false);
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("5.6.7.8").is_ok());
    }

    #[tokio::test]
    async fn al_expirar_la_ventana_se_vuelve_a_permitir() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_millis(50), false);
        assert!(limiter.check("1.2.3.4").is_ok());
        assert!(limiter.check("1.2.3.4").is_err());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(limiter.check("1.2.3.4").is_ok());
    }

    #[tokio::test]
    async fn las_claves_antiguas_se_puran() {
        let limiter = RegisterRateLimiter::with_options(Duration::from_millis(50), false);
        assert!(limiter.check("1.2.3.4").is_ok());
        tokio::time::sleep(Duration::from_millis(80)).await;
        // La siguiente comprobación purga las entradas caducadas.
        assert!(limiter.check("5.6.7.8").is_ok());
        assert_eq!(limiter.len(), 1, "la entrada caducada debe haberse purgado");
    }

    #[test]
    fn client_key_usa_la_entrada_derecha_con_proxy_de_confianza() {
        // Caddy añade la IP real al final; la izquierda podría ser spoofing.
        let req = request_with_xff("203.0.113.5, 10.0.0.1", [127, 0, 0, 1]);
        assert_eq!(client_key(&req, true).unwrap(), "10.0.0.1");
    }

    #[test]
    fn client_key_canonicaliza_ipv4_mapeada() {
        let req = request_with_xff("::ffff:10.0.0.1", [127, 0, 0, 1]);
        assert_eq!(client_key(&req, true).unwrap(), "10.0.0.1");
    }

    #[test]
    fn client_key_ignora_xff_sin_proxy_de_confianza() {
        // Sin proxy, la cabecera es del cliente: no se debe confiar en ella.
        let req = request_with_xff("203.0.113.5", [192, 0, 2, 1]);
        assert_eq!(client_key(&req, false).unwrap(), "192.0.2.1");
    }

    #[test]
    fn client_key_con_proxy_y_sin_xff_falla_cerrado() {
        let mut req = Request::builder().body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 4321))));
        assert!(client_key(&req, true).is_err());
    }

    #[test]
    fn client_key_con_proxy_y_xff_basura_falla_cerrado() {
        let req = request_with_xff("no-es-una-ip", [192, 0, 2, 1]);
        assert!(client_key(&req, true).is_err());
    }

    #[test]
    fn client_key_usa_la_conexion_sin_proxy() {
        let mut req = Request::builder().body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 9], 5555))));
        assert_eq!(client_key(&req, false).unwrap(), "192.0.2.9");
    }

    #[test]
    fn client_key_sin_conexion_comparte_cubeta() {
        let req = Request::builder().body(Body::empty()).unwrap();
        assert_eq!(client_key(&req, false).unwrap(), UNKNOWN_KEY);
    }

    /// Router de prueba que replica el cableado de `main.rs`: `/api/register`
    /// con el límite y `/health` sin él, con handlers de stub (no tocan la DB).
    fn test_app(window: Duration, trust_proxy: bool) -> Router {
        let limiter = Arc::new(RegisterRateLimiter::with_options(window, trust_proxy));
        let register_routes = Router::new()
            .route("/api/register", post(|| async { StatusCode::OK }))
            .route_layer(middleware::from_fn_with_state(limiter, rate_limit_register));
        Router::new()
            .route("/health", get(|| async { StatusCode::OK }))
            .merge(register_routes)
    }

    /// Lanza una petición al router y devuelve `(status, Retry-After)`.
    async fn call(
        app: Router,
        uri: &str,
        method: Method,
        xff: Option<&str>,
    ) -> (StatusCode, Option<String>) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(xff) = xff {
            builder = builder.header(X_FORWARDED_FOR, xff);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let response = app.oneshot(req).await.unwrap();
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        (response.status(), retry_after)
    }

    #[tokio::test]
    async fn la_primera_peticion_pasa_y_la_segunda_recibe_429() {
        let app = test_app(Duration::from_secs(60), false);

        let (first, _) = call(app.clone(), "/api/register", Method::POST, None).await;
        assert_eq!(first, StatusCode::OK, "la primera petición debe pasar");

        let (second, retry_after) = call(app, "/api/register", Method::POST, None).await;
        assert_eq!(
            second,
            StatusCode::TOO_MANY_REQUESTS,
            "la segunda debe rechazarse"
        );
        let secs: u64 = retry_after
            .expect("el 429 debe incluir la cabecera Retry-After")
            .parse()
            .expect("Retry-After debe ser un número de segundos");
        assert!(
            (1..=60).contains(&secs),
            "Retry-After fuera de rango: {secs}"
        );
    }

    #[tokio::test]
    async fn el_limite_solo_afecta_a_la_ruta_de_registro() {
        let app = test_app(Duration::from_secs(60), false);

        // Health sin límite: dos peticiones seguidas pasan.
        let (h1, _) = call(app.clone(), "/health", Method::GET, None).await;
        let (h2, _) = call(app.clone(), "/health", Method::GET, None).await;
        assert_eq!(h1, StatusCode::OK);
        assert_eq!(
            h2,
            StatusCode::OK,
            "las rutas sin límite no deben verse afectadas"
        );

        // Registro limitado: la segunda se rechaza.
        let (r1, _) = call(app.clone(), "/api/register", Method::POST, None).await;
        let (r2, _) = call(app, "/api/register", Method::POST, None).await;
        assert_eq!(r1, StatusCode::OK);
        assert_eq!(r2, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn las_ips_distintas_tienen_cubetas_independientes() {
        let app = test_app(Duration::from_secs(60), true);

        let (a, _) = call(
            app.clone(),
            "/api/register",
            Method::POST,
            Some("203.0.113.5"),
        )
        .await;
        let (b, _) = call(
            app.clone(),
            "/api/register",
            Method::POST,
            Some("198.51.100.7"),
        )
        .await;
        assert_eq!(a, StatusCode::OK);
        assert_eq!(b, StatusCode::OK, "IPs distintas no deben compartir cubeta");

        // Repitiendo la primera IP, sigue limitada.
        let (c, _) = call(app, "/api/register", Method::POST, Some("203.0.113.5")).await;
        assert_eq!(c, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn con_proxy_de_confianza_sin_xff_se_rechaza_con_403() {
        let app = test_app(Duration::from_secs(60), true);
        let (status, _) = call(app, "/api/register", Method::POST, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[test]
    fn el_limite_por_dispositivo_permite_hasta_el_maximo() {
        let limiter = DashboardRateLimiter::with_options(Duration::from_secs(60), 2);
        let device = Uuid::new_v4();
        assert!(limiter.check(device).is_ok());
        assert!(limiter.check(device).is_ok());
        assert!(limiter.check(device).is_err());
        assert!(
            limiter.check(Uuid::new_v4()).is_ok(),
            "otro dispositivo no se ve afectado"
        );
    }
}
