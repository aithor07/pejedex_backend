//! Endpoint consolidado del panel marítimo.
//!
//! Valida la posición, resuelve la estación de mareas, consulta en paralelo
//! meteorología y oleaje (Open-Meteo, críticos: si fallan → 502) y las mareas
//! (Portus/IHM, con presupuesto propio: nunca bloquean más de unos segundos).
//! Calcula en el servidor las efemérides solares y lunares, la fase lunar,
//! los períodos solunar y el índice de actividad, devolviendo el mismo JSON
//! que consume la app (`MarineDashboardPayload` + `warnings` fuera del
//! payload).
//!
//! La caché se consulta en dos niveles (L1 en proceso, L2 en Postgres) y las
//! peticiones simultáneas de la misma clave se serializan con *single-flight*:
//! solo una consulta las APIs externas y el resto espera y reutiliza el
//! resultado. Los campos propios de cada petición (etiqueta, coordenadas,
//! distancia y avisos) se reconstruyen al servir la caché, de modo que una
//! entrada compartida nunca filtra datos de otro usuario.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use jiff::{Timestamp, civil};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::api::astronomy::{
    compute_lunar_events, compute_solar_events, format_local_hm, moon_phase_at,
};
use crate::api::error::{ErrorResponse, bad_gateway, bad_request};
use crate::api::marine::{MarineDay, SwellBlock, fetch_marine_daily};
use crate::api::solunar::{SolunarPeriod, compute_solunar_day};
use crate::api::tides::{TideEvent, TideForecastResult, fetch_tide_forecast, forecast_date_window};
use crate::api::time::{day_name_es, local_midnight_utc, today_canary_iso};
use crate::api::weather::{
    FORECAST_DAYS, WeatherBlock, WeatherDay, WindBlock, fetch_weather_daily,
};
use crate::database::cache::{self, CacheExpectation, CachedDashboard};
use crate::state::AppState;
use crate::stations::{
    GeoCoords, StationResolution, TideStation, find_station_by_id, haversine_km,
    resolve_nearest_station,
};

/// Ruta del endpoint consolidado del panel.
pub const DASHBOARD_ROUTE: &str = "/api/dashboard";

/// Presupuesto máximo de la capa de mareas. Las mareas no son críticas: si
/// Portus/IHM tardan más, se sirve el panel con avisos.
const TIDE_BUDGET: Duration = Duration::from_secs(3);

/// Longitud máxima de la etiqueta de ubicación que aporta la app.
const MAX_LABEL_CHARS: usize = 120;

const TIDE_TIMEOUT_WARNING: &str =
    "No se pudo consultar la predicción de mareas a tiempo; se muestran el resto de datos.";

/// Parámetros de consulta del endpoint.
#[derive(Debug, Deserialize)]
pub struct DashboardQuery {
    /// Latitud en grados decimales (WGS84).
    pub lat: f64,
    /// Longitud en grados decimales (WGS84).
    pub lon: f64,
    /// Id de la estación mareográfica elegida a mano; `None` = la más cercana.
    #[serde(default)]
    pub station_id: Option<String>,
    /// Origen de la posición (`gps`, `manual` o `default`); ausente = `gps`.
    #[serde(default)]
    pub source: Option<String>,
    /// Etiqueta legible de la ubicación (nombre de la ciudad o calle del
    /// geocodificado inverso que hace la app); ausente = nombre de la estación.
    #[serde(default)]
    pub label: Option<String>,
}

impl DashboardQuery {
    /// Valida los rangos de las coordenadas, el origen de la posición y la
    /// etiqueta. Devuelve `Err` con el motivo. Un `NaN` o infinito también
    /// queda rechazado (las comparaciones con `NaN` son siempre falsas, así
    /// que no pasa el filtro de rango).
    pub fn validate(&self) -> Result<(), String> {
        if !(-90.0..=90.0).contains(&self.lat) {
            return Err("lat debe estar entre -90 y 90".to_string());
        }
        if !(-180.0..=180.0).contains(&self.lon) {
            return Err("lon debe estar entre -180 y 180".to_string());
        }
        match self.source.as_deref() {
            None | Some("gps" | "manual" | "default") => {}
            Some(_) => {
                return Err("source debe ser 'gps', 'manual' o 'default'".to_string());
            }
        } //La etiqueta la aporta la app y se devuelve en la respuesta; se acota
        //para que no pueda inflar la caché ni las respuestas.
        if let Some(label) = self.label.as_deref() {
            if label.chars().count() > MAX_LABEL_CHARS {
                return Err(format!(
                    "label no puede superar los {MAX_LABEL_CHARS} caracteres"
                ));
            }
            if label.chars().any(char::is_control) {
                return Err("label contiene caracteres no permitidos".to_string());
            }
        }
        Ok(())
    }
}

/// Origen de la posición normalizado: ausente se trata como `gps` (la app
/// siempre lo envía; el parámetro es opcional para llamadas directas).
fn position_source(query: &DashboardQuery) -> &'static str {
    match query.source.as_deref() {
        Some("manual") => "manual",
        Some("default") => "default",
        _ => "gps",
    }
}

/// Coordenadas ecoeadas en la respuesta (mismo formato que la app).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordsResponse {
    pub latitude: f64,
    pub longitude: f64,
}

/// Efemérides solares del día (horas locales `HH:MM`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SolarEphemeris {
    pub sunrise: Option<String>,
    pub sunset: Option<String>,
}

/// Efemérides lunares y fase del día (horas locales `HH:MM`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LunarEphemeris {
    pub moonrise: Option<String>,
    pub moonset: Option<String>,
    /// Tránsito superior (paso por el meridiano superior).
    pub upper_transit: Option<String>,
    /// Tránsito inferior / nadir (paso por el meridiano inferior).
    pub lower_transit: Option<String>,
    pub phase_name: String,
    /// Porcentaje de superficie lunar iluminado (0–100).
    pub illumination_pct: i64,
    /// Ángulo de fase en grados (0 = luna nueva, 180 = luna llena).
    pub phase_angle_deg: f64,
    pub waxing: bool,
}

/// Día del pronóstico consolidado: meteorología + oleaje + mareas +
/// efemérides + solunar + índice de actividad (contrato `DailyForecast`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDay {
    /// Fecha local Canarias `YYYY-MM-DD`.
    pub date: String,
    /// Nombre del día en español, p. ej. `viernes`.
    pub day_name: String,
    /// Iniciales del día en español, p. ej. `vie`.
    pub day_short: String,
    pub weather: WeatherBlock,
    pub wind: WindBlock,
    pub swell: SwellBlock,
    /// Eventos de marea del día (vacío si la fuente no cubre la fecha).
    pub tides: Vec<TideEvent>,
    pub solar: SolarEphemeris,
    pub lunar: LunarEphemeris,
    pub solunar: Vec<SolunarPeriod>,
    /// Índice de actividad pesquera normalizado (0–100).
    pub activity_index: i64,
}

/// Respuesta del panel: posición, estación resuelta, pronóstico diario y
/// avisos no bloqueantes (posición de respaldo y mareas degradadas).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardResponse {
    /// Nombre o etiqueta de la ubicación actual.
    pub location_label: String,
    /// Origen de la posición (`gps`, `manual` o `default`).
    pub position_source: &'static str,
    pub coords: CoordsResponse,
    pub station_id: &'static str,
    pub station_name: &'static str,
    pub station_distance_km: f64,
    /// Fecha y hora de la última sincronización (ISO UTC).
    pub last_synced_at: String,
    /// Los días de pronóstico (todo el panel fusionado por fecha).
    pub days: Vec<DashboardDay>,
    /// Avisos no bloqueantes del panel (posición de respaldo, mareas).
    pub warnings: Vec<String>,
}

/// Handler del endpoint consolidado.
pub async fn dashboard(
    State(state): State<AppState>,
    Query(params): Query<DashboardQuery>,
) -> Result<Json<Value>, (StatusCode, Json<ErrorResponse>)> {
    params.validate().map_err(bad_request)?;

    let now = Timestamp::now();
    let today = today_canary_iso(now);
    let coords = GeoCoords {
        latitude: params.lat,
        longitude: params.lon,
    };

    // La estación elegida a mano gobierna solo las mareas; si no hay, se usa
    // la más cercana a la posición (igual que en la app).
    let resolution = match params.station_id.as_deref() {
        Some(id) => {
            let station = find_station_by_id(id)
                .ok_or_else(|| bad_request(format!("Estación desconocida: '{id}'")))?;
            let distance = haversine_km(
                coords,
                GeoCoords {
                    latitude: station.latitude,
                    longitude: station.longitude,
                },
            );
            StationResolution {
                station,
                distance_km: (distance * 100.0).round() / 100.0,
            }
        }
        None => resolve_nearest_station(coords),
    };

    // La etiqueta de ubicación la aporta la app (geocodificado inverso
    // propio); sin ella, se usa el nombre de la estación.
    let location_label = params
        .label
        .clone()
        .unwrap_or_else(|| resolution.station.name.to_string());
    let source = position_source(&params);
    let station = resolution.station;
    let distance_km = resolution.distance_km;

    let key = cache::cache_key(station.id, coords, &today);
    let expectation = CacheExpectation {
        coords,
        station_id: station.id,
        now,
        today: today.clone(),
    };

    let render = |payload: &Value| {
        render_cached(
            payload,
            location_label.clone(),
            source,
            coords,
            station,
            distance_km,
            fresh_warnings(source),
        )
    };

    // L1: caché en proceso. Es el camino caliente y no toca ni Postgres ni
    // las APIs externas.
    if let Some(entry) = state.cache.get(&key, &expectation).await {
        return Ok(Json(render(&entry.payload)?));
    }

    // Single-flight: solo un solicitante por clave consulta las fuentes.
    let flight = state.cache.flight(&key).await;
    let guard = flight.lock().await;

    // Otro solicitante pudo rellenar la caché mientras esperábamos.
    if let Some(entry) = state.cache.get(&key, &expectation).await {
        drop(guard);
        state.cache.release_flight(&key, &flight).await;
        return Ok(Json(render(&entry.payload)?));
    }

    // L2: caché persistida (sobrevive reinicios y sirve a otras instancias).
    match cache::load(&state.db, &key).await {
        Ok(Some(entry)) if cache::is_cache_valid(&entry, &expectation) => {
            let entry = Arc::new(entry);
            state.cache.put(key.clone(), entry.clone()).await;
            drop(guard);
            state.cache.release_flight(&key, &flight).await;
            return Ok(Json(render(&entry.payload)?));
        }
        Ok(_) => {}
        Err(error) => {
            //Best-effort: un fallo de la base de datos es un miss, no un error.
            tracing::warn!("No se pudo leer la caché del panel: {error}");
        }
    }

    // Miss: consulta externa y construcción del payload. Se hace en una
    // función aparte para liberar siempre el cerrojo de vuelo, incluso si la
    // consulta falla.
    let result = fetch_and_build(
        &state,
        &key,
        coords,
        station,
        distance_km,
        location_label,
        source,
        &today,
    )
    .await;

    drop(guard);
    state.cache.release_flight(&key, &flight).await;

    result.map(Json)
}

/// Consulta las fuentes externas, fusiona el panel, lo guarda en caché y
/// devuelve el payload completo de esta petición.
#[allow(clippy::too_many_arguments)]
async fn fetch_and_build(
    state: &AppState,
    key: &str,
    coords: GeoCoords,
    station: &'static TideStation,
    distance_km: f64,
    location_label: String,
    source: &'static str,
    today: &str,
) -> Result<Value, (StatusCode, Json<ErrorResponse>)> {
    let requested_dates = forecast_date_window(today, FORECAST_DAYS)
        .expect("la fecha local de hoy siempre es válida");

    // Meteorología y oleaje son críticos; las mareas tienen presupuesto
    // propio y, si se agota, se degradan a avisos.
    let (weather_result, marine_result, tide_result) = tokio::join!(
        fetch_weather_daily(&state.client, coords),
        fetch_marine_daily(&state.client, coords),
        fetch_tides_with_budget(&state.client, station, &requested_dates),
    );
    let weather_days = weather_result.map_err(|error| upstream_error("la meteorología", &error))?;
    let marine_days = marine_result.map_err(|error| upstream_error("el oleaje", &error))?;

    let mut warnings = fresh_warnings(source);
    let tide_warnings = tide_result.warnings.clone();
    warnings.extend(tide_warnings.iter().cloned());

    let days = merge_days(
        &weather_days,
        &marine_days,
        &tide_result.events_by_date,
        coords.latitude,
        coords.longitude,
    )
    .map_err(|message| upstream_error("el pronóstico consolidado", &message))?;

    let response = DashboardResponse {
        location_label,
        position_source: source,
        coords: CoordsResponse {
            latitude: coords.latitude,
            longitude: coords.longitude,
        },
        station_id: station.id,
        station_name: station.name,
        station_distance_km: distance_km,
        // Equivalente a `new Date().toISOString()` de la app.
        last_synced_at: Timestamp::now().to_string(),
        days,
        warnings,
    };

    let payload = serde_json::to_value(&response)
        .map_err(|error| internal_cache_error("serializar la respuesta", &error))?;

    // A la caché solo van datos de la estación: nunca la etiqueta ni las
    // coordenadas exactas del usuario que hizo la petición. Los avisos de
    // mareas sí se guardan porque describen la calidad del payload cacheado.
    let cached_payload = serde_json::json!({
        "stationId": payload.get("stationId").cloned().unwrap_or(Value::Null),
        "lastSyncedAt": payload.get("lastSyncedAt").cloned().unwrap_or(Value::Null),
        "days": payload.get("days").cloned().unwrap_or(Value::Null),
        "warnings": tide_warnings,
    });

    let entry = Arc::new(CachedDashboard {
        latitude: coords.latitude,
        longitude: coords.longitude,
        fetched_at: Timestamp::now(),
        payload: cached_payload.clone(),
    });
    state.cache.put(key.to_string(), entry).await;

    //Escritura best-effort: un fallo se registra y no rompe la respuesta.
    if let Ok(date) = today.parse::<civil::Date>() {
        match cache::store(
            &state.db,
            key,
            station.id,
            date,
            coords,
            Timestamp::now(),
            &cached_payload,
        )
        .await
        {
            Ok(()) => {}
            Err(error) => tracing::warn!("No se pudo guardar la caché del panel: {error}"),
        }
    }

    Ok(payload)
}

/// Reconstruye la respuesta a partir del payload de estación y los datos de
/// la petición actual. Es lo que evita que un usuario reciba la etiqueta o
/// las coordenadas de otro.
fn render_cached(
    payload: &Value,
    location_label: String,
    source: &'static str,
    coords: GeoCoords,
    station: &'static TideStation,
    distance_km: f64,
    warnings: Vec<String>,
) -> Result<Value, (StatusCode, Json<ErrorResponse>)> {
    let mut object = payload.as_object().cloned().ok_or_else(|| {
        internal_cache_error("reconstruir la respuesta", &"payload no es un objeto")
    })?;

    object.insert("locationLabel".to_string(), Value::String(location_label));
    object.insert(
        "positionSource".to_string(),
        Value::String(source.to_string()),
    );
    object.insert(
        "coords".to_string(),
        serde_json::json!({
            "latitude": coords.latitude,
            "longitude": coords.longitude,
        }),
    );
    object.insert(
        "stationId".to_string(),
        Value::String(station.id.to_string()),
    );
    object.insert(
        "stationName".to_string(),
        Value::String(station.name.to_string()),
    );
    object.insert(
        "stationDistanceKm".to_string(),
        serde_json::json!(distance_km),
    );
    // Los avisos propios de la petición (posición de respaldo) van primero;
    // después los que describen el payload cacheado (mareas degradadas), que
    // si no se conservarían solo en el primer *miss*.
    let mut all_warnings = warnings;
    if let Some(stored) = object.get("warnings").and_then(Value::as_array) {
        all_warnings.extend(stored.iter().filter_map(Value::as_str).map(str::to_string));
    }
    object.insert(
        "warnings".to_string(),
        Value::Array(all_warnings.into_iter().map(Value::String).collect()),
    );

    Ok(Value::Object(object))
}

/// Consulta las mareas con un presupuesto acotado. Nunca propaga error: si
/// se agota el tiempo, devuelve un resultado vacío con un aviso.
async fn fetch_tides_with_budget(
    client: &reqwest::Client,
    station: &'static TideStation,
    dates: &[String],
) -> TideForecastResult {
    match tokio::time::timeout(TIDE_BUDGET, fetch_tide_forecast(client, station, dates)).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(
                "Tiempo de espera agotado consultando mareas; se sirve el panel degradado"
            );
            TideForecastResult {
                events_by_date: BTreeMap::new(),
                warnings: vec![TIDE_TIMEOUT_WARNING.to_string()],
            }
        }
    }
}

/// Error 502 saneado: el cliente recibe un identificador de correlación y el
/// detalle queda en los logs.
fn upstream_error(what: &str, error: &dyn std::fmt::Display) -> (StatusCode, Json<ErrorResponse>) {
    let reference = Uuid::new_v4();
    tracing::error!(%reference, "Fallo obteniendo {what}: {error}");
    bad_gateway(format!(
        "No se pudo obtener {what} (referencia {reference})"
    ))
}

/// Error interno de la caché (serialización/forma del payload).
fn internal_cache_error(
    what: &str,
    error: &dyn std::fmt::Display,
) -> (StatusCode, Json<ErrorResponse>) {
    let reference = Uuid::new_v4();
    tracing::error!(%reference, "Fallo al {what}: {error}");
    bad_gateway(format!(
        "No se pudo preparar la respuesta del panel (referencia {reference})"
    ))
}

/// Avisos frescos de una petición: solo el consejo de posición de respaldo.
fn fresh_warnings(source: &str) -> Vec<String> {
    if source == "default" {
        vec![
            "Ubicación no disponible: se muestran datos de Las Palmas de Gran Canaria.".to_string(),
        ]
    } else {
        Vec::new()
    }
}

/// Fusiona meteorología y oleaje por fecha, engancha las mareas de cada día y
/// calcula la capa astronómica completa (efemérides solar y lunar, fase lunar
/// a mediodía local, períodos solunar e índice de actividad). La
/// meteorología manda el orden de los días y cada día requiere su entrada de
/// oleaje (si falta, es un error: el oleaje es crítico). Los días sin mareas
/// quedan con lista vacía.
fn merge_days(
    weather_days: &[WeatherDay],
    marine_days: &[MarineDay],
    tide_events: &BTreeMap<String, Vec<TideEvent>>,
    latitude: f64,
    longitude: f64,
) -> Result<Vec<DashboardDay>, String> {
    let marine_by_date: HashMap<&str, &MarineDay> = marine_days
        .iter()
        .map(|day| (day.date.as_str(), day))
        .collect();

    let mut days = Vec::with_capacity(weather_days.len());
    for (index, weather_day) in weather_days.iter().enumerate() {
        let marine_day = marine_by_date
            .get(weather_day.date.as_str())
            .ok_or_else(|| format!("No hay datos de oleaje para {}", weather_day.date))?;

        let solar = compute_solar_events(&weather_day.date, latitude, longitude)?;
        let lunar = compute_lunar_events(&weather_day.date, latitude, longitude)?;

        // La fase se evalúa a mediodía local: medianoche UTC del día + 12 h.
        let midnight_ms = local_midnight_utc(&weather_day.date)?.as_millisecond() as f64;
        let phase = moon_phase_at(midnight_ms + 12.0 * 3_600_000.0);

        let previous_mean_hpa = if index > 0 {
            Some(weather_days[index - 1].weather.pressure_mean_hpa)
        } else {
            None
        };

        let solunar = compute_solunar_day(
            &lunar,
            &weather_day.date,
            &weather_day.weather,
            previous_mean_hpa,
            phase.phase_angle_deg,
        )?;

        let (day_name, day_short) = day_name_es(&weather_day.date)?;

        days.push(DashboardDay {
            date: weather_day.date.clone(),
            day_name,
            day_short,
            weather: weather_day.weather.clone(),
            wind: weather_day.wind.clone(),
            swell: marine_day.swell.clone(),
            tides: tide_events
                .get(weather_day.date.as_str())
                .cloned()
                .unwrap_or_default(),
            solar: SolarEphemeris {
                sunrise: solar.sunrise_ms.map(format_local_hm),
                sunset: solar.sunset_ms.map(format_local_hm),
            },
            lunar: LunarEphemeris {
                moonrise: lunar.moonrise_ms.map(format_local_hm),
                moonset: lunar.moonset_ms.map(format_local_hm),
                upper_transit: lunar.upper_transit_ms.map(format_local_hm),
                lower_transit: lunar.lower_transit_ms.map(format_local_hm),
                phase_name: phase.name,
                illumination_pct: phase.illumination_pct,
                phase_angle_deg: phase.phase_angle_deg,
                waxing: phase.waxing,
            },
            solunar: solunar.periods,
            activity_index: solunar.activity_index,
        });
    }

    Ok(days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tides::{TideKind, TideSource};

    const LAS_PALMAS_LAT: f64 = 28.1236;
    const LAS_PALMAS_LON: f64 = -15.4363;

    #[test]
    fn consulta_valida_se_deserializa_y_valida() {
        let query: DashboardQuery = serde_json::from_str(
            r#"{"lat": 28.15, "lon": -15.42, "station_id": "las-palmas", "source": "manual", "label": "Puerto de Arrecife"}"#,
        )
        .unwrap();
        assert!(query.validate().is_ok());
        assert_eq!(query.station_id.as_deref(), Some("las-palmas"));
        assert_eq!(query.source.as_deref(), Some("manual"));
        assert_eq!(query.label.as_deref(), Some("Puerto de Arrecife"));
    }

    #[test]
    fn la_estacion_es_opcional() {
        let query: DashboardQuery =
            serde_json::from_str(r#"{"lat": 28.15, "lon": -15.42}"#).unwrap();
        assert_eq!(query.station_id, None);
        assert_eq!(query.source, None);
        assert_eq!(query.label, None);
        assert!(query.validate().is_ok());
        // Sin `source` explícito, la posición se trata como GPS.
        assert_eq!(position_source(&query), "gps");
    }

    #[test]
    fn source_invalido_se_rechaza() {
        let query: DashboardQuery =
            serde_json::from_str(r#"{"lat": 28.15, "lon": -15.42, "source": "wifi"}"#).unwrap();
        assert!(query.validate().is_err());
    }

    #[test]
    fn los_tres_origenes_de_posicion_se_aceptan() {
        for source in ["gps", "manual", "default"] {
            let query: DashboardQuery = serde_json::from_str(&format!(
                r#"{{"lat": 28.15, "lon": -15.42, "source": "{source}"}}"#
            ))
            .unwrap();
            assert!(
                query.validate().is_ok(),
                "source '{source}' debe ser válido"
            );
            assert_eq!(position_source(&query), source);
        }
    }

    #[test]
    fn latitud_fuera_de_rango_se_rechaza() {
        let query = DashboardQuery {
            lat: 95.0,
            lon: -15.42,
            station_id: None,
            source: None,
            label: None,
        };
        assert!(query.validate().is_err());
    }

    #[test]
    fn longitud_fuera_de_rango_se_rechaza() {
        let query = DashboardQuery {
            lat: 28.15,
            lon: 181.0,
            station_id: None,
            source: None,
            label: None,
        };
        assert!(query.validate().is_err());
    }

    #[test]
    fn nan_se_rechaza() {
        let query = DashboardQuery {
            lat: f64::NAN,
            lon: -15.42,
            station_id: None,
            source: None,
            label: None,
        };
        assert!(query.validate().is_err());
    }

    #[test]
    fn una_etiqueta_demasiado_larga_o_con_controles_se_rechaza() {
        let query = DashboardQuery {
            lat: 28.15,
            lon: -15.42,
            station_id: None,
            source: None,
            label: Some("x".repeat(MAX_LABEL_CHARS + 1)),
        };
        assert!(query.validate().is_err());

        let query = DashboardQuery {
            label: Some("casa\u{0007}de".to_string()),
            ..query
        };
        assert!(query.validate().is_err());

        let query = DashboardQuery {
            label: Some("x".repeat(MAX_LABEL_CHARS)),
            ..query
        };
        assert!(query.validate().is_ok());
    }

    fn weather_day(date: &str) -> WeatherDay {
        WeatherDay {
            date: date.to_string(),
            weather: WeatherBlock {
                temp_max_c: 21.0,
                temp_min_c: 17.0,
                weather_code: 1,
                condition_label: "Mayormente despejado".to_string(),
                icon: "weather-partly-cloudy".to_string(),
                pressure_mean_hpa: 1018.0,
                pressure_max_hpa: 1020.0,
                pressure_min_hpa: 1015.0,
            },
            wind: WindBlock {
                speed_kn: 10.0,
                speed_kmh: 18.5,
                direction_deg: 45.0,
                direction_label: "NE".to_string(),
            },
        }
    }

    fn marine_day(date: &str) -> MarineDay {
        MarineDay {
            date: date.to_string(),
            swell: SwellBlock {
                wave_height_max_m: 1.2,
                wave_period_max_s: 7.0,
                wave_direction_deg: Some(315.0),
                wave_direction_label: Some("NO".to_string()),
            },
        }
    }

    #[test]
    fn la_fusion_parea_por_fecha_y_conserva_el_orden() {
        let weather = vec![weather_day("2026-12-13"), weather_day("2026-12-14")];
        // El oleaje viene en orden invertido: la fusión manda la meteorología.
        let marine = vec![marine_day("2026-12-14"), marine_day("2026-12-13")];

        let days = merge_days(
            &weather,
            &marine,
            &BTreeMap::new(),
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, "2026-12-13");
        assert_eq!(days[0].swell.wave_height_max_m, 1.2);
        assert_eq!(days[0].weather.condition_label, "Mayormente despejado");
        assert_eq!(days[1].date, "2026-12-14");
        // Sin mareas para ninguna fecha: cada día queda con lista vacía.
        assert!(days[0].tides.is_empty());
        assert!(days[1].tides.is_empty());
    }

    #[test]
    fn un_dia_sin_oleaje_es_un_error() {
        let weather = vec![weather_day("2026-12-13"), weather_day("2026-12-14")];
        let marine = vec![marine_day("2026-12-13")];

        let error = merge_days(
            &weather,
            &marine,
            &BTreeMap::new(),
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap_err();
        assert_eq!(error, "No hay datos de oleaje para 2026-12-14");
    }

    #[test]
    fn engancha_las_mareas_de_cada_dia() {
        let weather = vec![weather_day("2026-12-13"), weather_day("2026-12-14")];
        let marine = vec![marine_day("2026-12-13"), marine_day("2026-12-14")];

        let mut tide_events = BTreeMap::new();
        tide_events.insert(
            "2026-12-13".to_string(),
            vec![TideEvent {
                kind: TideKind::Pleamar,
                time: "09:05".to_string(),
                local_iso: "2026-12-13T09:05".to_string(),
                height_m: 1.85,
                source: TideSource::Portus,
            }],
        );

        let days = merge_days(
            &weather,
            &marine,
            &tide_events,
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap();
        assert_eq!(days[0].tides.len(), 1);
        assert_eq!(days[0].tides[0].time, "09:05");
        // El día 14 no tiene mareas: lista vacía, no error.
        assert!(days[1].tides.is_empty());
    }

    #[test]
    fn cada_dia_lleva_su_capa_astronomica() {
        let weather = vec![weather_day("2026-12-13")];
        let marine = vec![marine_day("2026-12-13")];

        let days = merge_days(
            &weather,
            &marine,
            &BTreeMap::new(),
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap();
        let day = &days[0];
        assert_eq!(day.day_name, "domingo");
        assert_eq!(day.day_short, "dom");
        assert_eq!(day.solar.sunrise.as_deref(), Some("07:44"));
        assert_eq!(day.solar.sunset.as_deref(), Some("18:07"));
        assert_eq!(day.lunar.moonrise.as_deref(), Some("11:04"));
        assert_eq!(day.lunar.moonset.as_deref(), Some("22:02"));
        assert_eq!(day.lunar.upper_transit.as_deref(), Some("16:31"));
        assert_eq!(day.lunar.lower_transit.as_deref(), Some("04:08"));
        assert_eq!(day.lunar.phase_name, "Luna creciente");
        assert_eq!(day.lunar.illumination_pct, 17);
        assert!(day.lunar.waxing);
        // Cuatro períodos solunar ordenados por hora de inicio.
        assert_eq!(day.solunar.len(), 4);
        assert_eq!(
            day.solunar[0].anchor,
            crate::api::solunar::SolunarAnchor::Nadir
        );
        assert_eq!(day.solunar[0].start, "03:08");
        // Índice de actividad en la escala 0–100.
        assert!((0..=100).contains(&day.activity_index));
    }

    #[test]
    fn el_indice_usa_la_tendencia_del_dia_anterior() {
        let marine = vec![marine_day("2026-12-13")];
        let mut estable = weather_day("2026-12-13");
        estable.weather.pressure_mean_hpa = 1018.0;
        estable.weather.pressure_max_hpa = 1020.0;
        estable.weather.pressure_min_hpa = 1015.0;

        let mut volatile = weather_day("2026-12-13");
        volatile.weather.pressure_mean_hpa = 1005.0;
        volatile.weather.pressure_max_hpa = 1012.0;
        volatile.weather.pressure_min_hpa = 998.0;

        let without_prev = merge_days(
            &[volatile.clone()],
            &marine,
            &BTreeMap::new(),
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap();
        let with_prev = merge_days(
            &[weather_day("2026-12-12"), estable.clone()],
            &[marine_day("2026-12-12"), marine_day("2026-12-13")],
            &BTreeMap::new(),
            LAS_PALMAS_LAT,
            LAS_PALMAS_LON,
        )
        .unwrap();

        assert!(with_prev[1].activity_index > without_prev[0].activity_index);
    }

    #[test]
    fn la_cache_compartida_no_filtra_la_etiqueta_ni_las_coordenadas_del_escritor() {
        // Payload tal y como se guarda en caché: solo datos de la estación.
        let stored = serde_json::json!({
            "stationId": "las-palmas",
            "lastSyncedAt": "2026-12-13T12:00:00Z",
            "days": [{ "date": "2026-12-13" }],
            "warnings": ["mareas degradadas"],
        });
        let station = find_station_by_id("las-palmas").unwrap();
        let coords = GeoCoords {
            latitude: 28.1,
            longitude: -15.4,
        };

        let rendered = render_cached(
            &stored,
            "Calle del otro usuario".to_string(),
            "gps",
            coords,
            station,
            1.5,
            vec!["aviso".to_string()],
        )
        .unwrap();

        assert_eq!(rendered["locationLabel"], "Calle del otro usuario");
        assert_eq!(rendered["coords"]["latitude"], 28.1);
        assert_eq!(rendered["stationName"], "Las Palmas de Gran Canaria");
        assert_eq!(rendered["days"][0]["date"], "2026-12-13");
        assert_eq!(rendered["lastSyncedAt"], "2026-12-13T12:00:00Z");
        // Los avisos de la petición y los del payload cacheado se combinan.
        assert_eq!(rendered["warnings"][0], "aviso");
        assert_eq!(rendered["warnings"][1], "mareas degradadas");
        // La etiqueta nueva sustituye a cualquier resto previo.
        assert_ne!(rendered["days"], serde_json::Value::Null);
    }

    #[test]
    fn un_payload_de_cache_que_no_es_objeto_se_rechaza_sin_filtrar_detalle() {
        let station = find_station_by_id("las-palmas").unwrap();
        let error = render_cached(
            &serde_json::json!("basura"),
            "x".to_string(),
            "gps",
            GeoCoords {
                latitude: 28.1,
                longitude: -15.4,
            },
            station,
            0.0,
            Vec::new(),
        )
        .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_GATEWAY);
        assert!(!error.1.0.error.contains("payload no es un objeto"));
    }
}
