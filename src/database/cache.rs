//! Persistencia y caché en proceso del panel marítimo.
//!
//! El panel es caro: cada *miss* consulta meteorología, oleaje y mareas
//! (varias APIs externas). La caché tiene dos niveles:
//!
//! * **L1** (`DashboardCache`): `HashMap` en proceso protegido por
//!   `RwLock`, con una entrada por `(estación, día, celda geográfica)`.
//!   Sirve la mayoría de peticiones sin tocar Postgres ni las APIs.
//! * **L2** (tabla `dashboard_cache`): persistencia por la misma clave, para
//!   sobrevivir reinicios y compartir datos entre instancias.
//!
//! La clave incluye una celda de 0,05° (~5 km) que garantiza que cualquier
//! punto de la celda está a menos de la geovalla de 10 km del centro
//! guardado, de modo que todas las peticiones de la celda comparten entrada
//! en vez de sobrescribirse mutuamente.
//!
//! El payload guardado solo contiene datos de la estación (`stationId`,
//! `lastSyncedAt`, `days`). Los campos propios de cada petición
//! (`locationLabel`, `coords`, `positionSource`, `stationName`,
//! `stationDistanceKm`, `warnings`) se reconstruyen al servir, para no
//! filtrar la etiqueta/posición de un usuario a otros usuarios de la misma
//! celda.
//!
//! La caché es best-effort: ningún fallo debe romper la carga del panel, así
//! que el handler trata los errores de lectura como *miss* y los de escritura
//! como un simple aviso.

use jiff::{Timestamp, civil};
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

use crate::stations::{GeoCoords, haversine_km};

/// Vida de la caché: 60 minutos.
pub const CACHE_TTL_MS: i64 = 60 * 60_000;

/// Geovalla: 10 km.
pub const CACHE_GEOFENCE_KM: f64 = 10.0;

/// Lado de la celda geográfica de la clave, en grados (~5,5 km de latitud).
/// La diagonal de la celda queda por debajo de la geovalla de 10 km, así que
/// una entrada siempre es válida para cualquier punto de su celda.
pub const CACHE_CELL_DEGREES: f64 = 0.05;

/// Entradas máximas en L1 antes de purgar las caducadas.
const MAX_L1_ENTRIES: usize = 512;

/// Cerrojos de vuelo máximos antes de retirar los que ya nadie usa.
const MAX_FLIGHTS: usize = 256;

/// Entrada del panel: coordenadas e instante de obtención para las
/// comprobaciones de vigencia, más el payload de la estación.
pub struct CachedDashboard {
    /// Latitud del centro de la celda con la que se obtuvo el payload.
    pub latitude: f64,
    /// Longitud del centro de la celda con la que se obtuvo el payload.
    pub longitude: f64,
    /// Instante (UTC) en el que se obtuvo el payload.
    pub fetched_at: Timestamp,
    /// Payload de la estación (`stationId`, `lastSyncedAt`, `days`).
    pub payload: Value,
}

/// Lo que la petición actual espera, para validar una entrada en caché.
pub struct CacheExpectation<'a> {
    /// Coordenadas actuales de la petición.
    pub coords: GeoCoords,
    /// Estación mareográfica a la que resuelve la petición (elegida a mano o
    /// la más cercana a las coordenadas actuales).
    pub station_id: &'a str,
    /// Instante actual (UTC).
    pub now: Timestamp,
    /// Día local de Canarias de hoy (`YYYY-MM-DD`).
    pub today: String,
}

/// Normaliza una coordenada al centro de su celda.
fn cell_center(value: f64) -> f64 {
    let cell = (value / CACHE_CELL_DEGREES).round() * CACHE_CELL_DEGREES;
    // Evita "-0.00" como representación distinta de "0.00".
    if cell == 0.0 { 0.0 } else { cell }
}

/// Clave de caché: estación + día local + celda geográfica. Incluir el día
/// hace que el cambio de fecha invalide la entrada sin ninguna lógica extra.
pub fn cache_key(station_id: &str, coords: GeoCoords, today: &str) -> String {
    format!(
        "{}:{}:{:.2}:{:.2}",
        station_id,
        today,
        cell_center(coords.latitude),
        cell_center(coords.longitude),
    )
}

/// Valida una entrada en caché contra la petición actual. Solo es válida si
/// se cumplen las cuatro condiciones a la vez:
///
/// 1. **TTL**: la antigüedad está entre 0 y 60 minutos (un reloj que fue
///    hacia atrás invalida la entrada).
/// 2. **Día calendario**: el payload sigue cubriendo el día en curso
///    (`payload.days[0].date === today`).
/// 3. **Geovalla**: el desplazamiento respecto a las coordenadas guardadas
///    no supera los 10 km.
/// 4. **Estación**: la estación del payload coincide con la esperada.
pub fn is_cache_valid(entry: &CachedDashboard, expectation: &CacheExpectation) -> bool {
    let age_ms = (expectation.now - entry.fetched_at).as_millis() as i64;
    if !(0..=CACHE_TTL_MS).contains(&age_ms) {
        return false;
    }

    let first_day_date = entry
        .payload
        .get("days")
        .and_then(Value::as_array)
        .and_then(|days| days.first())
        .and_then(|day| day.get("date"))
        .and_then(Value::as_str);
    if first_day_date != Some(expectation.today.as_str()) {
        return false;
    }

    let cached_coords = GeoCoords {
        latitude: entry.latitude,
        longitude: entry.longitude,
    };
    if haversine_km(cached_coords, expectation.coords) > CACHE_GEOFENCE_KM {
        return false;
    }

    entry.payload.get("stationId").and_then(Value::as_str) == Some(expectation.station_id)
}

/// Caché L1 en proceso con *single-flight* por clave.
#[derive(Default)]
pub struct DashboardCache {
    entries: RwLock<HashMap<String, Arc<CachedDashboard>>>,
    flights: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl DashboardCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Devuelve la entrada si sigue siendo válida para la petición actual.
    pub async fn get(
        &self,
        key: &str,
        expectation: &CacheExpectation<'_>,
    ) -> Option<Arc<CachedDashboard>> {
        let entries = self.entries.read().await;
        let entry = entries.get(key)?;
        if is_cache_valid(entry, expectation) {
            Some(entry.clone())
        } else {
            None
        }
    }

    /// Guarda (o sustituye) una entrada. Si se alcanza el tope, purga las
    /// caducadas y, si aun así sigue lleno, va desalojando las más antiguas:
    /// un cliente que rote coordenadas no puede hacer crecer el mapa sin
    /// límite.
    pub async fn put(&self, key: String, entry: Arc<CachedDashboard>) {
        let mut entries = self.entries.write().await;
        if entries.len() >= MAX_L1_ENTRIES {
            let now = Timestamp::now();
            entries
                .retain(|_, cached| (now - cached.fetched_at).as_millis() as i64 <= CACHE_TTL_MS);
            while entries.len() >= MAX_L1_ENTRIES {
                let oldest = entries
                    .iter()
                    .min_by_key(|(_, cached)| cached.fetched_at)
                    .map(|(key, _)| key.clone());
                match oldest {
                    Some(key) => {
                        entries.remove(&key);
                    }
                    None => break,
                }
            }
        }
        entries.insert(key, entry);
    }

    /// Obtiene el cerrojo de vuelo de una clave. Solo un solicitante lo
    /// mantiene mientras consulta las fuentes; el resto espera y luego
    /// vuelve a comprobar la caché (single-flight).
    pub async fn flight(&self, key: &str) -> Arc<Mutex<()>> {
        let mut flights = self.flights.lock().await;
        // Si una petición se cancela mientras vuela, su cerrojo queda en el
        // mapa; se retiran los que ya nadie referencia para acotar la memoria.
        if flights.len() >= MAX_FLIGHTS {
            flights.retain(|_, flight| Arc::strong_count(flight) > 1);
        }
        flights
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Retira el cerrojo de vuelo cuando ya no hace falta. Se compara por
    /// puntero para no borrar uno más nuevo creado por otra petición.
    pub async fn release_flight(&self, key: &str, flight: &Arc<Mutex<()>>) {
        let mut flights = self.flights.lock().await;
        if flights
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, flight))
        {
            flights.remove(key);
        }
    }

    /// Número de entradas en L1 (solo tests).
    #[cfg(test)]
    async fn len(&self) -> usize {
        self.entries.read().await.len()
    }
}

/// Lee la entrada persistida con esa clave, o `None` si no existe.
pub async fn load(pool: &PgPool, key: &str) -> Result<Option<CachedDashboard>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT lat, lon, fetched_at, payload FROM dashboard_cache WHERE cache_key = $1",
    )
    .bind(key)
    .fetch_optional(pool)
    .await?;

    row.map(|row| -> Result<CachedDashboard, sqlx::Error> {
        Ok(CachedDashboard {
            latitude: row.get("lat"),
            longitude: row.get("lon"),
            fetched_at: row.get::<jiff_sqlx::Timestamp, _>("fetched_at").to_jiff(),
            payload: row.get("payload"),
        })
    })
    .transpose()
}

/// Persiste el payload con las coordenadas y el instante usados para las
/// comprobaciones de vigencia (upsert por clave).
pub async fn store(
    pool: &PgPool,
    key: &str,
    station_id: &str,
    date: civil::Date,
    coords: GeoCoords,
    fetched_at: Timestamp,
    payload: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO dashboard_cache (cache_key, station_id, cache_date, lat, lon, fetched_at, payload) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (cache_key) DO UPDATE SET \
             station_id = EXCLUDED.station_id, \
             cache_date = EXCLUDED.cache_date, \
             lat = EXCLUDED.lat, \
             lon = EXCLUDED.lon, \
             fetched_at = EXCLUDED.fetched_at, \
             payload = EXCLUDED.payload",
    )
    .bind(key)
    .bind(station_id)
    .bind(date.to_sqlx())
    .bind(coords.latitude)
    .bind(coords.longitude)
    .bind(fetched_at.to_sqlx())
    .bind(payload.clone())
    .execute(pool)
    .await?;
    Ok(())
}

/// Borra las filas de caché más antiguas que `keep_days` días. Se ejecuta
/// desde la tarea de mantenimiento, nunca en la ruta de una petición.
pub async fn purge_old(pool: &PgPool, keep_days: i32) -> Result<u64, sqlx::Error> {
    let result =
        sqlx::query("DELETE FROM dashboard_cache WHERE cache_date < CURRENT_DATE - $1::int")
            .bind(keep_days)
            .execute(pool)
            .await?;
    Ok(result.rows_affected())
}

/// Tiempo que se conservan las filas de caché antes de purgarlas.
pub const CACHE_RETENTION_DAYS: i32 = 7;

#[cfg(test)]
mod tests {
    use super::*;

    const LAS_PALMAS: GeoCoords = GeoCoords {
        latitude: 28.1236,
        longitude: -15.4363,
    };
    const TODAY: &str = "2026-12-13";

    fn now() -> Timestamp {
        "2026-12-13T12:00:00Z".parse().unwrap()
    }

    fn base_entry(now: Timestamp) -> CachedDashboard {
        CachedDashboard {
            latitude: LAS_PALMAS.latitude,
            longitude: LAS_PALMAS.longitude,
            fetched_at: now,
            payload: serde_json::json!({
                "stationId": "las-palmas",
                "days": [{ "date": TODAY }],
            }),
        }
    }

    fn expectation(coords: GeoCoords, station: &str, now: Timestamp) -> CacheExpectation<'_> {
        CacheExpectation {
            coords,
            station_id: station,
            now,
            today: TODAY.to_string(),
        }
    }

    #[test]
    fn una_entrada_fresca_es_valida() {
        let now = now();
        assert!(is_cache_valid(
            &base_entry(now),
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));
    }

    #[test]
    fn el_ttl_limite_es_valido_y_un_millonima_de_ms_menos_no() {
        let now = now();
        // Exactamente 60 minutos de antigüedad: sigue siendo válida.
        let expired = CachedDashboard {
            fetched_at: now - jiff::SignedDuration::from_millis(CACHE_TTL_MS),
            ..base_entry(now)
        };
        assert!(is_cache_valid(
            &expired,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));

        // Un milisegundo más: expirada.
        let expired = CachedDashboard {
            fetched_at: now - jiff::SignedDuration::from_millis(CACHE_TTL_MS + 1),
            ..base_entry(now)
        };
        assert!(!is_cache_valid(
            &expired,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));
    }

    #[test]
    fn un_reloj_que_fue_hacia_atras_invalida() {
        let now = now();
        // La entrada parece obtenida en el futuro: el reloj fue hacia atrás.
        let entry = CachedDashboard {
            fetched_at: now + jiff::SignedDuration::from_millis(1),
            ..base_entry(now)
        };
        assert!(!is_cache_valid(
            &entry,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));
    }

    #[test]
    fn el_cambio_de_dia_invalida() {
        let now = now();
        let entry = CachedDashboard {
            payload: serde_json::json!({
                "stationId": "las-palmas",
                "days": [{ "date": "2026-12-12" }],
            }),
            ..base_entry(now)
        };
        assert!(!is_cache_valid(
            &entry,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));
    }

    #[test]
    fn un_payload_sin_dias_o_sin_estacion_invalida() {
        let now = now();
        let without_days = CachedDashboard {
            payload: serde_json::json!({ "stationId": "las-palmas" }),
            ..base_entry(now)
        };
        assert!(!is_cache_valid(
            &without_days,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));

        let without_station = CachedDashboard {
            payload: serde_json::json!({ "days": [{ "date": TODAY }] }),
            ..base_entry(now)
        };
        assert!(!is_cache_valid(
            &without_station,
            &expectation(LAS_PALMAS, "las-palmas", now)
        ));
    }

    #[test]
    fn la_geovalla_de_10_km_es_el_limite() {
        let now = now();
        // 0.08° de latitud ≈ 8.9 km: dentro de la geovalla.
        let near = GeoCoords {
            latitude: LAS_PALMAS.latitude + 0.08,
            longitude: LAS_PALMAS.longitude,
        };
        assert!(is_cache_valid(
            &base_entry(now),
            &expectation(near, "las-palmas", now)
        ));

        // 0.09° de latitud ≈ 10.01 km: fuera de la geovalla.
        let far = GeoCoords {
            latitude: LAS_PALMAS.latitude + 0.09,
            longitude: LAS_PALMAS.longitude,
        };
        assert!(!is_cache_valid(
            &base_entry(now),
            &expectation(far, "las-palmas", now)
        ));
    }

    #[test]
    fn otra_estacion_invalida() {
        let now = now();
        assert!(!is_cache_valid(
            &base_entry(now),
            &expectation(LAS_PALMAS, "arrecife", now)
        ));
    }

    #[test]
    fn la_clave_agrupa_puntos_de_la_misma_celda_y_separa_estacion_y_dia() {
        let base = cache_key("las-palmas", LAS_PALMAS, TODAY);
        let nearby = GeoCoords {
            latitude: LAS_PALMAS.latitude + 0.001,
            longitude: LAS_PALMAS.longitude + 0.001,
        };
        assert_eq!(base, cache_key("las-palmas", nearby, TODAY), "misma celda");

        assert_ne!(
            base,
            cache_key("arrecife", LAS_PALMAS, TODAY),
            "otra estación"
        );
        assert_ne!(
            base,
            cache_key("las-palmas", LAS_PALMAS, "2026-12-14"),
            "otro día"
        );

        // La celda siempre queda dentro de la geovalla de 10 km.
        let cell_center = GeoCoords {
            latitude: (LAS_PALMAS.latitude / CACHE_CELL_DEGREES).round() * CACHE_CELL_DEGREES,
            longitude: (LAS_PALMAS.longitude / CACHE_CELL_DEGREES).round() * CACHE_CELL_DEGREES,
        };
        assert!(haversine_km(LAS_PALMAS, cell_center) <= CACHE_GEOFENCE_KM);
    }

    #[tokio::test]
    async fn la_cache_l1_sirve_entradas_frescas_y_descarta_las_caducadas() {
        let cache = DashboardCache::new();
        let now = now();
        let key = cache_key("las-palmas", LAS_PALMAS, TODAY);
        cache.put(key.clone(), Arc::new(base_entry(now))).await;

        assert_eq!(cache.len().await, 1);
        assert!(
            cache
                .get(&key, &expectation(LAS_PALMAS, "las-palmas", now))
                .await
                .is_some()
        );

        let later = now + jiff::SignedDuration::from_mins(61);
        assert!(
            cache
                .get(&key, &expectation(LAS_PALMAS, "las-palmas", later))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn la_cache_l1_no_crece_por_encima_del_tope() {
        let cache = DashboardCache::new();
        let now = now();
        // Inserta más entradas frescas que el tope: todas son válidas, así
        // que la purga por TTL no basta y debe desalojar las más antiguas.
        for index in 0..(MAX_L1_ENTRIES + 10) {
            let mut entry = base_entry(now);
            entry.fetched_at = now + jiff::SignedDuration::from_millis(index as i64);
            cache.put(format!("clave-{index}"), Arc::new(entry)).await;
        }
        assert!(
            cache.len().await <= MAX_L1_ENTRIES,
            "la caché debe quedar acotada al tope"
        );
    }

    #[tokio::test]
    async fn guarda_y_recupera_la_cache_en_postgres_con_jiff() {
        let _ = dotenvy::from_filename(".env");
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let Ok(pool) = crate::database::connection::create_pool(&url).await else {
            eprintln!("sin conexión a Postgres: se omite el test de integración");
            return;
        };

        let key = format!("test-jiff:{}", uuid::Uuid::new_v4());
        let date: civil::Date = "2026-12-13".parse().unwrap();
        let fetched_at: Timestamp = "2026-12-13T12:00:00.123456Z".parse().unwrap();
        let payload = serde_json::json!({
            "stationId": "las-palmas",
            "lastSyncedAt": "2026-12-13T12:00:00Z",
            "days": [],
        });

        store(
            &pool,
            &key,
            "las-palmas",
            date,
            LAS_PALMAS,
            fetched_at,
            &payload,
        )
        .await
        .expect("debe guardar la entrada");
        let loaded = load(&pool, &key)
            .await
            .expect("debe leer la entrada")
            .expect("la entrada debe existir");
        assert_eq!(
            loaded.fetched_at, fetched_at,
            "TIMESTAMPTZ conserva microsegundos"
        );
        assert_eq!(loaded.latitude, LAS_PALMAS.latitude);
        assert_eq!(loaded.longitude, LAS_PALMAS.longitude);
        assert_eq!(loaded.payload, payload);

        sqlx::query("DELETE FROM dashboard_cache WHERE cache_key = $1")
            .bind(&key)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn el_cerrojo_de_vuelo_es_exclusivo_por_clave() {
        let cache = DashboardCache::new();
        let first = cache.flight("clave").await;
        let second = cache.flight("clave").await;
        assert!(Arc::ptr_eq(&first, &second), "misma clave, mismo cerrojo");

        let other = cache.flight("otra").await;
        assert!(
            !Arc::ptr_eq(&first, &other),
            "claves distintas, cerrojos distintos"
        );

        cache.release_flight("clave", &first).await;
        assert!(!Arc::ptr_eq(&cache.flight("clave").await, &first));
    }
}
