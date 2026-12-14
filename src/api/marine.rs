//! Capa marina del panel: oleaje (Open-Meteo Marine). Port fiel de
//! `marineService.ts` de la app: misma URL, mismos parámetros y la misma
//! excepción suave con la dirección del oleaje (puede ser `null` en mar en
//! calma sin invalidar el día). Las mareas (Portus/IHM) viven en `tides.rs`.
//!
//! El oleaje es **crítico** para el panel: cualquier respuesta incompleta
//! es un error, no un dato degradado.

use std::fmt;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::api::weather::{APP_TIMEZONE, FORECAST_DAYS, compass_label};
use crate::stations::GeoCoords;

/// Open-Meteo Marine API (oleaje y condiciones del mar).
pub const OPEN_METEO_MARINE_URL: &str = "https://marine-api.open-meteo.com/v1/marine";

/// Variables diarias que se piden a Open-Meteo Marine, en el orden de la app.
const DAILY_FIELDS: &str = "wave_height_max,wave_period_max,wave_direction_dominant";

/// Timeout por defecto de las peticiones HTTP (12 s, igual que en weather.rs).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

/// Error de la capa marina. El mensaje ya es legible para el cliente.
#[derive(Debug, Clone)]
pub struct MarineError(pub String);

impl fmt::Display for MarineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MarineError {}

/// Oleaje diario consolidado de un día (contrato del panel).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarineDay {
    /// Fecha local Canarias `YYYY-MM-DD`.
    pub date: String,
    pub swell: SwellBlock,
}

/// Bloque de oleaje del día.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwellBlock {
    /// Altura máxima de ola en metros.
    pub wave_height_max_m: f64,
    /// Período de ola en segundos.
    pub wave_period_max_s: f64,
    /// Dirección del oleaje en grados (grados de procedencia); `None` si el
    /// modelo no devuelve dirección dominante (p. ej. mar en calma).
    pub wave_direction_deg: Option<f64>,
    /// Rumbos en español de la dirección; `None` si no hay dirección.
    pub wave_direction_label: Option<String>,
}

/// Respuesta cruda de Open-Meteo Marine. Todo opcional a propósito: la
/// validación estricta se hace debajo, replicando el `requireNumber` de la app.
#[derive(Debug, Deserialize)]
struct MarineResponse {
    daily: Option<DailyBlock>,
}

#[derive(Debug, Deserialize)]
struct DailyBlock {
    time: Option<Vec<Option<String>>>,
    wave_height_max: Option<Vec<Option<f64>>>,
    wave_period_max: Option<Vec<Option<f64>>>,
    wave_direction_dominant: Option<Vec<Option<f64>>>,
}

/// Consulta el oleaje diario de 7 días para unas coordenadas.
///
/// Rechaza si la respuesta es incompleta: el oleaje es crítico para el
/// panel, así que cualquier fallo se propaga como error.
pub async fn fetch_marine_daily(
    client: &Client,
    coords: GeoCoords,
) -> Result<Vec<MarineDay>, MarineError> {
    let params = [
        ("latitude", coords.latitude.to_string()),
        ("longitude", coords.longitude.to_string()),
        ("daily", DAILY_FIELDS.to_string()),
        ("timezone", APP_TIMEZONE.to_string()),
        ("forecast_days", FORECAST_DAYS.to_string()),
    ];

    let response = client
        .get(OPEN_METEO_MARINE_URL)
        .header("Accept", "application/json")
        .query(&params)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                MarineError("Tiempo de espera agotado al consultar Open-Meteo Marine".to_string())
            } else {
                MarineError(format!(
                    "No se pudo conectar con Open-Meteo Marine: {error}"
                ))
            }
        })?;

    if !response.status().is_success() {
        return Err(MarineError(format!(
            "El servidor respondió {} al consultar Open-Meteo Marine",
            response.status().as_u16()
        )));
    }

    let body = response.text().await.map_err(|error| {
        MarineError(format!(
            "No se pudo conectar con Open-Meteo Marine: {error}"
        ))
    })?;

    parse_marine_response(&body)
}

/// Valida y convierte el cuerpo JSON de Open-Meteo Marine a `MarineDay[]`.
/// Separado del fetch para poder probarse sin red.
pub fn parse_marine_response(body: &str) -> Result<Vec<MarineDay>, MarineError> {
    let parsed: MarineResponse = serde_json::from_str(body).map_err(|_| {
        MarineError("Respuesta inválida del servidor al consultar Open-Meteo Marine".to_string())
    })?;

    let daily = parsed.daily.ok_or_else(|| {
        MarineError("Open-Meteo Marine no devolvió la previsión de oleaje diaria".to_string())
    })?;

    let times = daily
        .time
        .as_ref()
        .filter(|times| !times.is_empty())
        .ok_or_else(|| {
            MarineError("Open-Meteo Marine no devolvió la previsión de oleaje diaria".to_string())
        })?;

    let mut days = Vec::with_capacity(times.len());
    for (index, raw_date) in times.iter().enumerate() {
        let date = raw_date.as_deref().unwrap_or("");
        if date.parse::<jiff::civil::Date>().is_err() {
            return Err(MarineError(format!(
                "Open-Meteo Marine devolvió una fecha inválida en la posición {index}"
            )));
        }

        let wave_height_max_m =
            require_f64(&daily.wave_height_max, index, "wave_height_max", date)?;
        let wave_period_max_s =
            require_f64(&daily.wave_period_max, index, "wave_period_max", date)?;

        // La dirección dominante puede faltar (mar en calma) sin invalidar
        // el día: se mapea a `None`, igual que `readWaveDirection` en la app.
        let wave_direction_deg = read_wave_direction(&daily.wave_direction_dominant, index);

        days.push(MarineDay {
            date: date.to_string(),
            swell: SwellBlock {
                wave_height_max_m,
                wave_period_max_s,
                wave_direction_label: wave_direction_deg.map(|deg| compass_label(deg).to_string()),
                wave_direction_deg,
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
) -> Result<f64, MarineError> {
    values
        .as_ref()
        .and_then(|values| values.get(index))
        .and_then(|value| value.as_ref())
        .copied()
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            MarineError(format!(
                "Open-Meteo Marine no devolvió \"{field}\" para {date}"
            ))
        })
}

/// Lee la dirección dominante del oleaje: puede ser `null` (mar en calma)
/// sin que el resto de la previsión sea inválida.
fn read_wave_direction(values: &Option<Vec<Option<f64>>>, index: usize) -> Option<f64> {
    values
        .as_ref()
        .and_then(|values| values.get(index))
        .and_then(|value| value.as_ref())
        .copied()
        .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "daily": {
            "time": ["2026-12-13", "2026-12-14"],
            "wave_height_max": [1.3, 0.8],
            "wave_period_max": [7.2, 6.1],
            "wave_direction_dominant": [315.0, null]
        }
    }"#;

    #[test]
    fn el_fixture_completo_se_convierte_a_dias() {
        let days = parse_marine_response(FIXTURE).unwrap();
        assert_eq!(days.len(), 2);

        let first = &days[0];
        assert_eq!(first.date, "2026-12-13");
        assert_eq!(first.swell.wave_height_max_m, 1.3);
        assert_eq!(first.swell.wave_period_max_s, 7.2);
        assert_eq!(first.swell.wave_direction_deg, Some(315.0));
        assert_eq!(first.swell.wave_direction_label.as_deref(), Some("NO"));

        // Mar en calma: dirección ausente, pero el día sigue siendo válido.
        let second = &days[1];
        assert_eq!(second.swell.wave_direction_deg, None);
        assert_eq!(second.swell.wave_direction_label, None);
    }

    #[test]
    fn el_json_serializado_usa_camel_case_del_contrato() {
        let days = parse_marine_response(FIXTURE).unwrap();
        let json = serde_json::to_value(&days[0]).unwrap();
        assert_eq!(json["date"], "2026-12-13");
        assert_eq!(json["swell"]["waveHeightMaxM"], 1.3);
        assert_eq!(json["swell"]["wavePeriodMaxS"], 7.2);
        assert_eq!(json["swell"]["waveDirectionDeg"], 315.0);
        assert_eq!(json["swell"]["waveDirectionLabel"], "NO");
    }

    #[test]
    fn sin_bloque_daily_es_un_error() {
        let error = parse_marine_response("{}").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no devolvió la previsión de oleaje")
        );
    }

    #[test]
    fn un_campo_requerido_nulo_es_un_error() {
        let body = r#"{
            "daily": {
                "time": ["2026-12-13"],
                "wave_height_max": [null],
                "wave_period_max": [7.2],
                "wave_direction_dominant": [315.0]
            }
        }"#;
        let error = parse_marine_response(body).unwrap_err();
        assert!(error.to_string().contains("wave_height_max"));
    }

    #[test]
    fn una_fecha_invalida_es_un_error() {
        let body = r#"{
            "daily": {
                "time": ["2026-13-45"],
                "wave_height_max": [1.3],
                "wave_period_max": [7.2],
                "wave_direction_dominant": [315.0]
            }
        }"#;
        let error = parse_marine_response(body).unwrap_err();
        assert!(error.to_string().contains("fecha inválida"));
    }

    #[test]
    fn un_cuerpo_que_no_es_json_es_un_error() {
        let error = parse_marine_response("no soy json").unwrap_err();
        assert!(error.to_string().contains("Respuesta inválida"));
    }
}
