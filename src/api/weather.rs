//! Consulta del pronóstico diario de Open-Meteo Forecast API.
//!
//! Port fiel de `weatherService.ts` de la app: misma URL, mismos parámetros,
//! misma validación estricta (la capa meteorológica es crítica para el panel:
//! cualquier respuesta incompleta es un error, no un dato degradado).
//! El parseo y la validación están separados del fetch para poder probarlos
//! sin red.

use std::fmt;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::stations::GeoCoords;

/// Open-Meteo Forecast API (meteorología y atmósfera).
pub const OPEN_METEO_FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";

/// Horizonte de pronóstico en días (igual que la app).
pub const FORECAST_DAYS: u32 = 7;

/// Zona horaria de referencia: `daily.time` coincide con el día local canario.
pub const APP_TIMEZONE: &str = "Atlantic/Canary";

/// Timeout por defecto de las peticiones HTTP (12 s, igual que la app).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

/// Variables diarias que se piden a Open-Meteo, en el mismo orden que la app.
const DAILY_FIELDS: &str = "temperature_2m_max,temperature_2m_min,weather_code,\
    wind_speed_10m_max,wind_direction_10m_dominant,surface_pressure_mean,\
    surface_pressure_max,surface_pressure_min";

/// Error de la capa meteorológica. El mensaje ya es legible para el cliente.
#[derive(Debug, Clone)]
pub struct WeatherError(pub String);

impl fmt::Display for WeatherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WeatherError {}

/// Pronóstico meteorológico diario consolidado de un día (contrato del panel).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherDay {
    /// Fecha local Canarias `YYYY-MM-DD`.
    pub date: String,
    pub weather: WeatherBlock,
    pub wind: WindBlock,
}

/// Bloque meteorológico del día.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherBlock {
    pub temp_max_c: f64,
    pub temp_min_c: f64,
    /// Código WMO de condición (Open-Meteo).
    pub weather_code: i64,
    pub condition_label: String,
    /// Nombre del glifo MaterialCommunityIcons que usa la app.
    pub icon: String,
    /// Presión atmosférica a nivel de superficie en hPa.
    pub pressure_mean_hpa: f64,
    pub pressure_max_hpa: f64,
    pub pressure_min_hpa: f64,
}

/// Bloque de viento del día.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindBlock {
    /// Velocidad máxima diaria en nudos.
    pub speed_kn: f64,
    /// Velocidad máxima diaria en km/h (convertida).
    pub speed_kmh: f64,
    /// Dirección dominante en grados (0 = N, 90 = E).
    pub direction_deg: f64,
    pub direction_label: String,
}

/// Respuesta cruda de Open-Meteo. Todo opcional a propósito: la validación
/// estricta se hace debajo, replicando el `requireNumber` de la app.
#[derive(Debug, Deserialize)]
struct ForecastResponse {
    daily: Option<DailyBlock>,
}

#[derive(Debug, Deserialize)]
struct DailyBlock {
    time: Option<Vec<Option<String>>>,
    temperature_2m_max: Option<Vec<Option<f64>>>,
    temperature_2m_min: Option<Vec<Option<f64>>>,
    weather_code: Option<Vec<Option<i64>>>,
    wind_speed_10m_max: Option<Vec<Option<f64>>>,
    wind_direction_10m_dominant: Option<Vec<Option<f64>>>,
    surface_pressure_mean: Option<Vec<Option<f64>>>,
    surface_pressure_max: Option<Vec<Option<f64>>>,
    surface_pressure_min: Option<Vec<Option<f64>>>,
}

/// Punto de la rosa de los vientos en español (16 rumbos).
const COMPASS_POINTS_16: [&str; 16] = [
    "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSO", "SO", "OSO", "O", "ONO", "NO",
    "NNO",
];

/// Punto de la rosa de los vientos a partir de grados (0 = N).
pub fn compass_label(direction_deg: f64) -> &'static str {
    let normalized = direction_deg.rem_euclid(360.0);
    let index = (normalized / 22.5).round() as usize % 16;
    COMPASS_POINTS_16[index]
}

/// Nudos a km/h, redondeado a un decimal (1 kn = 1.852 km/h).
pub fn knots_to_kmh(knots: f64) -> f64 {
    (knots * 1.852 * 10.0).round() / 10.0
}

/// Etiqueta y glifo asociados a un código de estado WMO (Open-Meteo).
/// Devuelve `("Condición desconocida", "weather-cloudy")` para códigos fuera
/// de la tabla, igual que el fallback de la app.
pub fn describe_weather_code(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("Despejado", "weather-sunny"),
        1 => ("Mayormente despejado", "weather-partly-cloudy"),
        2 => ("Parcialmente nublado", "weather-partly-cloudy"),
        3 => ("Nublado", "weather-cloudy"),
        45 => ("Niebla", "weather-fog"),
        48 => ("Niebla con escarcha", "weather-fog"),
        51 => ("Llovizna ligera", "weather-rainy"),
        53 => ("Llovizna", "weather-rainy"),
        55 => ("Llovizna intensa", "weather-pouring"),
        56 => ("Llovizna helada ligera", "weather-snowy-rainy"),
        57 => ("Llovizna helada intensa", "weather-snowy-rainy"),
        61 => ("Lluvia ligera", "weather-rainy"),
        63 => ("Lluvia", "weather-rainy"),
        65 => ("Lluvia intensa", "weather-pouring"),
        66 => ("Lluvia helada ligera", "weather-snowy-rainy"),
        67 => ("Lluvia helada intensa", "weather-snowy-rainy"),
        71 => ("Nieve ligera", "weather-snowy"),
        73 => ("Nieve", "weather-snowy"),
        75 => ("Nieve intensa", "weather-snowy-heavy"),
        77 => ("Granos de nieve", "weather-snowy"),
        80 => ("Chubascos ligeros", "weather-partly-rainy"),
        81 => ("Chubascos", "weather-rainy"),
        82 => ("Chubascos violentos", "weather-pouring"),
        85 => ("Chubascos de nieve ligeros", "weather-snowy-rainy"),
        86 => ("Chubascos de nieve intensos", "weather-snowy-rainy"),
        95 => ("Tormenta", "weather-lightning"),
        96 => ("Tormenta con granizo", "weather-lightning-rainy"),
        99 => ("Tormenta con granizo intensa", "weather-lightning-rainy"),
        _ => ("Condición desconocida", "weather-cloudy"),
    }
}

/// Consulta el pronóstico diario de 7 días para unas coordenadas.
///
/// Rechaza si la respuesta es incompleta: la capa meteorológica es crítica
/// para el panel, así que cualquier fallo se propaga como error.
pub async fn fetch_weather_daily(
    client: &Client,
    coords: GeoCoords,
) -> Result<Vec<WeatherDay>, WeatherError> {
    let params = [
        ("latitude", coords.latitude.to_string()),
        ("longitude", coords.longitude.to_string()),
        ("daily", DAILY_FIELDS.to_string()),
        ("timezone", APP_TIMEZONE.to_string()),
        ("forecast_days", FORECAST_DAYS.to_string()),
        ("wind_speed_unit", "kn".to_string()),
    ];

    let response = client
        .get(OPEN_METEO_FORECAST_URL)
        .header("Accept", "application/json")
        .query(&params)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                WeatherError("Tiempo de espera agotado al consultar Open-Meteo".to_string())
            } else {
                WeatherError(format!("No se pudo conectar con Open-Meteo: {error}"))
            }
        })?;

    if !response.status().is_success() {
        return Err(WeatherError(format!(
            "El servidor respondió {} al consultar Open-Meteo",
            response.status().as_u16()
        )));
    }

    let body = response
        .text()
        .await
        .map_err(|error| WeatherError(format!("No se pudo conectar con Open-Meteo: {error}")))?;

    parse_weather_response(&body)
}

/// Valida y convierte el cuerpo JSON de Open-Meteo a `WeatherDay[]`.
/// Separado del fetch para poder probarse sin red.
pub fn parse_weather_response(body: &str) -> Result<Vec<WeatherDay>, WeatherError> {
    let parsed: ForecastResponse = serde_json::from_str(body).map_err(|_| {
        WeatherError("Respuesta inválida del servidor al consultar Open-Meteo".to_string())
    })?;

    let daily = parsed.daily.ok_or_else(|| {
        WeatherError("Open-Meteo no devolvió la previsión meteorológica diaria".to_string())
    })?;

    let times = daily
        .time
        .as_ref()
        .filter(|times| !times.is_empty())
        .ok_or_else(|| {
            WeatherError("Open-Meteo no devolvió la previsión meteorológica diaria".to_string())
        })?;

    let mut days = Vec::with_capacity(times.len());
    for (index, raw_date) in times.iter().enumerate() {
        let date = raw_date.as_deref().unwrap_or("");
        if date.parse::<jiff::civil::Date>().is_err() {
            return Err(WeatherError(format!(
                "Open-Meteo devolvió una fecha inválida en la posición {index}"
            )));
        }

        let weather_code = require_i64(&daily.weather_code, index, "weather_code", date)?;
        let (condition_label, icon) = describe_weather_code(weather_code);

        let speed_kn = require_f64(&daily.wind_speed_10m_max, index, "wind_speed_10m_max", date)?;
        let direction_deg = require_f64(
            &daily.wind_direction_10m_dominant,
            index,
            "wind_direction_10m_dominant",
            date,
        )?;

        days.push(WeatherDay {
            date: date.to_string(),
            weather: WeatherBlock {
                temp_max_c: require_f64(
                    &daily.temperature_2m_max,
                    index,
                    "temperature_2m_max",
                    date,
                )?,
                temp_min_c: require_f64(
                    &daily.temperature_2m_min,
                    index,
                    "temperature_2m_min",
                    date,
                )?,
                weather_code,
                condition_label: condition_label.to_string(),
                icon: icon.to_string(),
                pressure_mean_hpa: require_f64(
                    &daily.surface_pressure_mean,
                    index,
                    "surface_pressure_mean",
                    date,
                )?,
                pressure_max_hpa: require_f64(
                    &daily.surface_pressure_max,
                    index,
                    "surface_pressure_max",
                    date,
                )?,
                pressure_min_hpa: require_f64(
                    &daily.surface_pressure_min,
                    index,
                    "surface_pressure_min",
                    date,
                )?,
            },
            wind: WindBlock {
                speed_kn,
                speed_kmh: knots_to_kmh(speed_kn),
                direction_deg,
                direction_label: compass_label(direction_deg).to_string(),
            },
        });
    }

    Ok(days)
}

/// Extrae un número finito de la posición `index`, o error con el campo y la
/// fecha, igual que el `requireNumber` de la app.
fn require_f64(
    values: &Option<Vec<Option<f64>>>,
    index: usize,
    field: &str,
    date: &str,
) -> Result<f64, WeatherError> {
    values
        .as_ref()
        .and_then(|values| values.get(index))
        .and_then(|value| value.as_ref())
        .copied()
        .filter(|value| value.is_finite())
        .ok_or_else(|| WeatherError(format!("Open-Meteo no devolvió \"{field}\" para {date}")))
}

/// Igual que `require_f64` pero para enteros (códigos WMO).
fn require_i64(
    values: &Option<Vec<Option<i64>>>,
    index: usize,
    field: &str,
    date: &str,
) -> Result<i64, WeatherError> {
    values
        .as_ref()
        .and_then(|values| values.get(index))
        .and_then(|value| value.as_ref())
        .copied()
        .ok_or_else(|| WeatherError(format!("Open-Meteo no devolvió \"{field}\" para {date}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "daily": {
            "time": ["2026-12-13", "2026-12-14"],
            "temperature_2m_max": [21.4, 22.0],
            "temperature_2m_min": [16.8, 17.2],
            "weather_code": [1, 3],
            "wind_speed_10m_max": [14.0, 9.5],
            "wind_direction_10m_dominant": [45.0, 200.0],
            "surface_pressure_mean": [1018.2, 1016.7],
            "surface_pressure_max": [1020.1, 1018.0],
            "surface_pressure_min": [1015.9, 1014.2]
        }
    }"#;

    #[test]
    fn la_rosa_de_los_vientos_cubre_los_16_rumbos() {
        assert_eq!(compass_label(0.0), "N");
        assert_eq!(compass_label(22.5), "NNE");
        assert_eq!(compass_label(45.0), "NE");
        assert_eq!(compass_label(90.0), "E");
        assert_eq!(compass_label(180.0), "S");
        assert_eq!(compass_label(200.0), "SSO");
        // Oeste en español es "O", no "W".
        assert_eq!(compass_label(270.0), "O");
        assert_eq!(compass_label(359.0), "N");
        // Ángulos negativos se normalizan igual que en la app.
        assert_eq!(compass_label(-90.0), "O");
    }

    #[test]
    fn nudos_a_kmh_redondea_a_un_decimal() {
        assert_eq!(knots_to_kmh(0.0), 0.0);
        assert_eq!(knots_to_kmh(10.0), 18.5);
        assert_eq!(knots_to_kmh(12.3), 22.8);
    }

    #[test]
    fn los_codigos_wmo_tienen_etiqueta_y_desconocidos_fallecan_suave() {
        assert_eq!(describe_weather_code(0), ("Despejado", "weather-sunny"));
        assert_eq!(
            describe_weather_code(65),
            ("Lluvia intensa", "weather-pouring")
        );
        assert_eq!(
            describe_weather_code(999),
            ("Condición desconocida", "weather-cloudy")
        );
    }

    #[test]
    fn el_fixture_completo_se_convierte_a_dias() {
        let days = parse_weather_response(FIXTURE).unwrap();
        assert_eq!(days.len(), 2);

        let first = &days[0];
        assert_eq!(first.date, "2026-12-13");
        assert_eq!(first.weather.temp_max_c, 21.4);
        assert_eq!(first.weather.weather_code, 1);
        assert_eq!(first.weather.condition_label, "Mayormente despejado");
        assert_eq!(first.weather.icon, "weather-partly-cloudy");
        assert_eq!(first.weather.pressure_mean_hpa, 1018.2);
        assert_eq!(first.wind.speed_kn, 14.0);
        assert_eq!(first.wind.speed_kmh, 25.9);
        assert_eq!(first.wind.direction_deg, 45.0);
        assert_eq!(first.wind.direction_label, "NE");

        let second = &days[1];
        assert_eq!(second.weather.condition_label, "Nublado");
        assert_eq!(second.wind.direction_label, "SSO");
    }

    #[test]
    fn el_json_serializado_usa_camel_case_del_contrato() {
        let days = parse_weather_response(FIXTURE).unwrap();
        let json = serde_json::to_value(&days[0]).unwrap();
        // Las claves van anidadas como en el contrato: weather.* y wind.*
        assert!(json["weather"].get("tempMaxC").is_some());
        assert!(json["weather"].get("pressureMeanHpa").is_some());
        assert!(json["weather"].get("conditionLabel").is_some());
        assert!(json["wind"].get("speedKn").is_some());
        assert!(json["wind"].get("speedKmh").is_some());
        assert!(json["wind"].get("directionLabel").is_some());
    }

    #[test]
    fn sin_bloque_daily_es_un_error() {
        let error = parse_weather_response("{}").unwrap_err();
        assert!(error.to_string().contains("no devolvió la previsión"));
    }

    #[test]
    fn un_campo_nulo_en_mitad_de_la_serie_es_un_error() {
        let body = r#"{
            "daily": {
                "time": ["2026-12-13"],
                "temperature_2m_max": [21.4],
                "temperature_2m_min": [16.8],
                "weather_code": [1],
                "wind_speed_10m_max": [null],
                "wind_direction_10m_dominant": [45.0],
                "surface_pressure_mean": [1018.2],
                "surface_pressure_max": [1020.1],
                "surface_pressure_min": [1015.9]
            }
        }"#;
        let error = parse_weather_response(body).unwrap_err();
        assert!(error.to_string().contains("wind_speed_10m_max"));
    }

    #[test]
    fn una_fecha_invalida_es_un_error() {
        let body = r#"{
            "daily": {
                "time": ["2026-13-45"],
                "temperature_2m_max": [21.4],
                "temperature_2m_min": [16.8],
                "weather_code": [1],
                "wind_speed_10m_max": [14.0],
                "wind_direction_10m_dominant": [45.0],
                "surface_pressure_mean": [1018.2],
                "surface_pressure_max": [1020.1],
                "surface_pressure_min": [1015.9]
            }
        }"#;
        let error = parse_weather_response(body).unwrap_err();
        assert!(error.to_string().contains("fecha inválida"));
    }

    #[test]
    fn un_cuerpo_que_no_es_json_es_un_error() {
        let error = parse_weather_response("no soy json").unwrap_err();
        assert!(error.to_string().contains("Respuesta inválida"));
    }
}
