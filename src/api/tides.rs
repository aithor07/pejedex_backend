//! Capa de mareas del panel: Puertos del Estado (Portus) e IHM.
//!
//! Port fiel de `tideService.ts` de la app. Estrategia (nunca lanza: los
//! problemas se comunican como `warnings`):
//!
//! 1. **Portus** (Puertos del Estado / REDMAR): extremos exactos de
//!    pleamar/bajamar. Si no hay extremos se recurre a la serie horaria del
//!    nivel de marea (refinamiento parabólico, mínimo 8 muestras).
//! 2. **IHM** (Instituto Hidrográfico de la Marina): cubre los días que
//!    Portus aún no publica (Portus solo llega ~3 días) y cualquier hueco,
//!    pidiendo los meses (`YYYYMM`) que falten en paralelo.
//! 3. Ambas fuentes hablan en UTC: los eventos se agrupan por fecha local
//!    Canarias y los duplicados entre fuentes (misma clase en una ventana de
//!    90 minutos) se descartan.
//!
//! El oleaje (Open-Meteo Marine) vive en `marine.rs`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::api::time::{
    add_days_to_date_iso, local_date_iso, local_date_time_iso, local_time_hm, parse_utc_timestamp,
    utc_instant_from_date_hour,
};
use crate::stations::TideStation;

/// API de predicción de mareas de Puertos del Estado (REDMAR).
pub const PORTUS_API_BASE_URL: &str = "https://portus.puertos.es/portussvr/api";

/// API de predicción de mareas del Instituto Hidrográfico de la Marina.
pub const IHM_TIDE_API_URL: &str = "https://ideihm.covam.es/api-ihm/getmarea";

/// Timeout de las peticiones a Portus e IHM (10 s, igual que en la app).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Ventana en la que dos extremos de fuentes distintas cuentan como duplicado.
const DUPLICATE_WINDOW: SignedDuration = SignedDuration::from_mins(90);

/// Clase de evento de marea.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TideKind {
    #[serde(rename = "pleamar")]
    Pleamar,
    #[serde(rename = "bajamar")]
    Bajamar,
}

/// Fuente del evento de marea.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TideSource {
    #[serde(rename = "portus")]
    Portus,
    #[serde(rename = "ihm")]
    Ihm,
}

/// Evento de marea del contrato del panel (`TideEvent` de la app).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TideEvent {
    pub kind: TideKind,
    /// Hora local Canarias `HH:MM`.
    pub time: String,
    /// Marca local `YYYY-MM-DDTHH:mm` (clave por día+hora).
    pub local_iso: String,
    /// Altura en metros, redondeada a 3 decimales.
    pub height_m: f64,
    pub source: TideSource,
}

/// Evento interno con instante UTC, para fusionar series de varias fuentes.
#[derive(Debug, Clone)]
struct TimedEvent {
    kind: TideKind,
    utc: Timestamp,
    height_m: f64,
    source: TideSource,
}

/// Resultado de la predicción de mareas: nunca es un error.
#[derive(Debug)]
pub struct TideForecastResult {
    /// Eventos agrupados por fecha local Canarias (`YYYY-MM-DD`), ordenados
    /// cronológicamente. Los días sin datos simplemente no aparecen.
    pub events_by_date: BTreeMap<String, Vec<TideEvent>>,
    /// Avisos no bloqueantes (fuentes caídas, días sin datos, etc.).
    pub warnings: Vec<String>,
}

/// Muestra cruda de la API de Portus.
#[derive(Debug, Deserialize)]
struct PortusSample {
    #[serde(default)]
    fecha: Option<String>,
    #[serde(default)]
    datos: Option<Vec<PortusParam>>,
}

/// Parámetro suelto de una muestra de Portus.
#[derive(Debug, Deserialize)]
struct PortusParam {
    #[serde(rename = "nombreParametro")]
    nombre_parametro: Option<String>,
    #[serde(default)]
    valor: Option<String>,
}

/// Item de la serie de extremos de marea de la IHM.
#[derive(Debug, Deserialize)]
struct IhmItem {
    #[serde(default)]
    fecha: Option<String>,
    #[serde(default)]
    hora: Option<String>,
    /// La IHM devuelve la altura como cadena; se acepta también número.
    #[serde(default)]
    altura: Option<serde_json::Value>,
    #[serde(default)]
    tipo: Option<String>,
}

/// Respuesta cruda de la IHM: `mareas.datos.marea[]`.
#[derive(Debug, Deserialize)]
struct IhmResponse {
    #[serde(default)]
    mareas: Option<IhmMareas>,
}

#[derive(Debug, Deserialize)]
struct IhmMareas {
    #[serde(default)]
    datos: Option<IhmDatos>,
}

#[derive(Debug, Deserialize)]
struct IhmDatos {
    #[serde(default)]
    marea: Option<Vec<IhmItem>>,
}

/// Busca el valor de un parámetro Portus por nombre (igual que `paramValue`).
fn param_value<'a>(sample: &'a PortusSample, name: &str) -> Option<&'a str> {
    sample
        .datos
        .as_ref()?
        .iter()
        .find(|param| param.nombre_parametro.as_deref() == Some(name))
        .and_then(|param| param.valor.as_deref())
}

/// Convierte una cadena a número finito (el `toFiniteNumber` de la app).
fn to_finite(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

/// Convierte un valor JSON (IHM) a número finito, aceptando cadena o número.
fn finite_from_value(value: &Option<serde_json::Value>) -> Option<f64> {
    match value {
        Some(serde_json::Value::Number(number)) => number.as_f64().filter(|v| v.is_finite()),
        Some(serde_json::Value::String(text)) => to_finite(text),
        _ => None,
    }
}

/// Construye un evento interno si el instante y la altura son válidos.
fn to_timed_event(
    utc: Option<Timestamp>,
    kind: TideKind,
    height_m: Option<f64>,
    source: TideSource,
) -> Option<TimedEvent> {
    Some(TimedEvent {
        kind,
        utc: utc?,
        height_m: height_m?,
        source,
    })
}

/// Convierte un evento interno al contrato público (hora local, ISO local).
fn to_public_event(event: &TimedEvent) -> TideEvent {
    TideEvent {
        kind: event.kind,
        time: local_time_hm(event.utc),
        local_iso: local_date_time_iso(event.utc),
        height_m: round_to(event.height_m, 3),
        source: event.source,
    }
}

/// Redondeo fiel a `Math.round` de JS: mitad hacia arriba (`floor(x + 0.5)`).
fn round_to(value: f64, decimals: u32) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    (value * factor + 0.5).floor() / factor
}

/// Detecta extremos locales de una serie horaria con refinamiento parabólico.
/// Devuelve vacío con menos de 8 muestras válidas (igual que en la app).
fn extrema_from_hourly_series(samples: &[PortusSample]) -> Vec<TimedEvent> {
    let mut points: Vec<(Timestamp, f64)> = Vec::new();

    for sample in samples {
        if let (Some(utc), Some(level)) = (
            sample.fecha.as_deref().and_then(parse_utc_timestamp),
            param_value(sample, "Marea (m)").and_then(to_finite),
        ) {
            points.push((utc, level));
        }
    }

    if points.len() < 8 {
        return Vec::new();
    }

    let mut events: Vec<TimedEvent> = Vec::new();

    for index in 1..points.len() - 1 {
        let (_prev_utc, prev_level) = points[index - 1];
        let (cur_utc, cur_level) = points[index];
        let (next_utc, next_level) = points[index + 1];

        let is_peak = cur_level > prev_level && cur_level >= next_level;
        let is_trough = cur_level < prev_level && cur_level <= next_level;
        if !is_peak && !is_trough {
            continue;
        }

        let denominator = prev_level - 2.0 * cur_level + next_level;
        let offset_hours = if denominator.abs() > 1e-9 {
            (0.5 * (prev_level - next_level)) / denominator
        } else {
            0.0
        };

        // El refinamiento se acota a ±media pasada entre muestras: la app
        // multiplica `offsetHours` por `stepMs` y trabaja en milisegundos.
        let step_ms = (next_utc - cur_utc).as_millis() as f64 / 2.0;
        let refined_ms = cur_utc.as_millisecond() as f64 + offset_hours.clamp(-1.0, 1.0) * step_ms;
        let refined = Timestamp::from_millisecond(refined_ms as i64).unwrap_or(cur_utc);

        if let Some(event) = to_timed_event(
            Some(refined),
            if is_peak {
                TideKind::Pleamar
            } else {
                TideKind::Bajamar
            },
            Some(cur_level),
            TideSource::Portus,
        ) {
            events.push(event);
        }
    }

    events
}

/// Convierte la respuesta de extremos de Portus a eventos internos.
fn parse_portus_extremes(samples: &[PortusSample]) -> Vec<TimedEvent> {
    let mut events: Vec<TimedEvent> = Vec::new();

    for sample in samples {
        let utc = sample.fecha.as_deref().and_then(parse_utc_timestamp);
        let indicator = match param_value(sample, "indicador") {
            Some(indicator) => indicator,
            None => continue,
        };
        let level = param_value(sample, "nivel").and_then(to_finite);

        let kind = match indicator.trim() {
            "1.0" | "1" => TideKind::Pleamar,
            "0.0" | "0" => TideKind::Bajamar,
            _ => continue,
        };

        if let Some(event) = to_timed_event(utc, kind, level, TideSource::Portus) {
            events.push(event);
        }
    }

    events
}

/// Convierte la serie de la IHM a eventos internos.
fn parse_ihm_series(items: &[IhmItem]) -> Vec<TimedEvent> {
    let mut events: Vec<TimedEvent> = Vec::new();

    for item in items {
        let (Some(fecha), Some(hora)) = (item.fecha.as_deref(), item.hora.as_deref()) else {
            continue;
        };
        let kind = match item.tipo.as_deref() {
            Some("pleamar") => TideKind::Pleamar,
            Some("bajamar") => TideKind::Bajamar,
            _ => continue,
        };

        let event = to_timed_event(
            utc_instant_from_date_hour(fecha, hora),
            kind,
            finite_from_value(&item.altura),
            TideSource::Ihm,
        );
        if let Some(event) = event {
            events.push(event);
        }
    }

    events
}

/// Añade eventos a `target` descartando los duplicados (misma clase dentro de
/// la ventana de 90 minutos), igual que `mergeEvents` de la app.
fn merge_events(target: &mut Vec<TimedEvent>, incoming: &[TimedEvent]) {
    for event in incoming {
        let duplicate = target.iter().any(|existing| {
            existing.kind == event.kind && (existing.utc - event.utc).abs() <= DUPLICATE_WINDOW
        });
        if !duplicate {
            target.push(event.clone());
        }
    }
}

/// Conjunto de fechas locales (de las pedidas) con al menos un evento.
fn dates_with_events(events: &[TimedEvent], wanted: &HashSet<String>) -> HashSet<String> {
    events
        .iter()
        .map(|event| local_date_iso(event.utc))
        .filter(|date| wanted.contains(date))
        .collect()
}

/// Agrupa eventos por fecha local pedida, ordenándolos cronológicamente.
fn group_by_local_date(
    events: &[TimedEvent],
    wanted: &HashSet<String>,
) -> BTreeMap<String, Vec<TideEvent>> {
    let mut grouped: BTreeMap<String, Vec<&TimedEvent>> = BTreeMap::new();

    for event in events {
        let date = local_date_iso(event.utc);
        if !wanted.contains(&date) {
            continue;
        }
        grouped.entry(date).or_default().push(event);
    }

    grouped
        .into_iter()
        .map(|(date, mut bucket)| {
            bucket.sort_by_key(|event| event.utc);
            (date, bucket.iter().copied().map(to_public_event).collect())
        })
        .collect()
}

/// Meses (`YYYYMM`) necesarios para cubrir un rango de fechas.
fn months_for_dates(dates: &[String]) -> Vec<String> {
    let mut months: BTreeSet<String> = BTreeSet::new();
    for date in dates {
        if date.len() >= 7 {
            months.insert(date[..7].replace('-', ""));
        }
    }
    months.into_iter().collect()
}

/// Consulta los extremos de marea de Portus para una estación.
async fn fetch_portus_extremes(
    client: &Client,
    station: &TideStation,
) -> Result<Vec<TimedEvent>, String> {
    let url = format!(
        "{PORTUS_API_BASE_URL}/predData/portus/SEA_LEVEL_PLEABAJA/{}",
        station.portus_id
    );
    let samples = fetch_portus_samples(client, &url, "extremos").await?;
    Ok(parse_portus_extremes(&samples))
}

/// Consulta la serie horaria de nivel del mar de Portus.
async fn fetch_portus_hourly(
    client: &Client,
    station: &TideStation,
) -> Result<Vec<PortusSample>, String> {
    let url = format!(
        "{PORTUS_API_BASE_URL}/predData/portus/SEA_LEVEL/{}",
        station.portus_id
    );
    fetch_portus_samples(client, &url, "horaria").await
}

/// Fetch compartido de Portus: la respuesta debe ser una matriz de muestras.
async fn fetch_portus_samples(
    client: &Client,
    url: &str,
    kind: &str,
) -> Result<Vec<PortusSample>, String> {
    let response = client
        .get(url)
        .header("Accept", "application/json")
        .query(&[("locale", "es")])
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                format!("Tiempo de espera agotado al consultar Puertos del Estado ({kind})")
            } else {
                format!("No se pudo conectar con Puertos del Estado ({kind}): {error}")
            }
        })?;

    if !response.status().is_success() {
        return Err(format!(
            "El servidor respondió {} al consultar Puertos del Estado ({kind})",
            response.status().as_u16()
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|error| format!("No se pudo conectar con Puertos del Estado ({kind}): {error}"))?;

    serde_json::from_str(&body)
        .map_err(|_| format!("Puertos del Estado no devolvió la predicción de {kind}"))
}

/// Consulta un mes (`YYYYMM`) de la IHM y devuelve su serie de extremos.
async fn fetch_ihm_month(
    client: &Client,
    ihm_port_id: &str,
    month: &str,
) -> Result<Vec<IhmItem>, String> {
    let response = client
        .get(IHM_TIDE_API_URL)
        .header("Accept", "application/json")
        .query(&[
            ("request", "gettide"),
            ("id", ihm_port_id),
            ("format", "json"),
            ("month", month),
        ])
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                "Tiempo de espera agotado al consultar la IHM".to_string()
            } else {
                format!("No se pudo conectar con la IHM: {error}")
            }
        })?;

    if !response.status().is_success() {
        return Err(format!(
            "El servidor respondió {} al consultar la IHM",
            response.status().as_u16()
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|error| format!("No se pudo conectar con la IHM: {error}"))?;

    let parsed: IhmResponse = serde_json::from_str(&body)
        .map_err(|_| "La IHM devolvió una respuesta inválida".to_string())?;

    Ok(parsed
        .mareas
        .and_then(|mareas| mareas.datos)
        .and_then(|datos| datos.marea)
        .unwrap_or_default())
}

/// Consulta la IHM para las fechas que faltan (uno o varios meses en
/// paralelo). Error si algún mes falla o la serie combinada está vacía.
async fn fetch_ihm_events(
    client: &Client,
    station: &TideStation,
    dates: &[String],
) -> Result<Vec<TimedEvent>, String> {
    let months = months_for_dates(dates);

    // Un task por mes, en orden: se awaiting en el mismo orden para que la
    // serie combinada sea determinista (igual que `Promise.all`).
    let mut tasks = Vec::with_capacity(months.len());
    for month in months {
        let client = client.clone();
        let ihm_port_id = station.ihm_port_id.to_string();
        tasks.push(tokio::spawn(async move {
            fetch_ihm_month(&client, &ihm_port_id, &month).await
        }));
    }

    let mut items: Vec<IhmItem> = Vec::new();
    for task in tasks {
        let batch = task
            .await
            .map_err(|_| "La IHM no devolvió la serie de mareas".to_string())?;
        items.extend(batch?);
    }

    if items.is_empty() {
        return Err("La IHM no devolvió la serie de mareas".to_string());
    }

    Ok(parse_ihm_series(&items))
}

/// Predicción de mareas para un conjunto de fechas locales Canarias.
///
/// Nunca falla: los problemas se comunican como `warnings`. Ver la
/// documentación del módulo para la estrategia Portus → Portus horaria → IHM.
pub async fn fetch_tide_forecast(
    client: &Client,
    station: &TideStation,
    dates: &[String],
) -> TideForecastResult {
    let wanted: HashSet<String> = dates.iter().cloned().collect();
    let mut collected: Vec<TimedEvent> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    let mut portus_available = false;
    match fetch_portus_extremes(client, station).await {
        Ok(extremes) => {
            collected.extend(extremes);
            portus_available = !collected.is_empty();
        }
        Err(_) => warnings.push("Sin extremos de marea de Puertos del Estado.".to_string()),
    }

    let covered_after_extremes = dates_with_events(&collected, &wanted);
    let missing_dates: Vec<String> = dates
        .iter()
        .filter(|date| !covered_after_extremes.contains(*date))
        .cloned()
        .collect();

    if !missing_dates.is_empty() {
        match fetch_portus_hourly(client, station).await {
            Ok(hourly) => {
                let derived = extrema_from_hourly_series(&hourly);
                let for_missing: Vec<TimedEvent> = derived
                    .into_iter()
                    .filter(|event| wanted.contains(&local_date_iso(event.utc)))
                    .collect();
                merge_events(&mut collected, &for_missing);
                if !for_missing.is_empty() {
                    portus_available = true;
                }
            }
            Err(_) => {
                if warnings.is_empty() {
                    warnings.push("Sin datos horarios de marea de Puertos del Estado.".to_string());
                }
            }
        }
    }

    let covered_after_portus = dates_with_events(&collected, &wanted);
    let still_missing: Vec<String> = dates
        .iter()
        .filter(|date| !covered_after_portus.contains(*date))
        .cloned()
        .collect();
    let still_missing_set: HashSet<String> = still_missing.iter().cloned().collect();

    if !still_missing.is_empty() {
        match fetch_ihm_events(client, station, &still_missing).await {
            Ok(ihm_events) => {
                let for_missing: Vec<TimedEvent> = ihm_events
                    .into_iter()
                    .filter(|event| still_missing_set.contains(&local_date_iso(event.utc)))
                    .collect();
                merge_events(&mut collected, &for_missing);
            }
            Err(_) => warnings.push("Sin datos de marea de la IHM.".to_string()),
        }
    }

    let grouped = group_by_local_date(&collected, &wanted);

    if grouped.is_empty() {
        warnings.push("No hay predicción de marea disponible para tu zona.".to_string());
    } else {
        let empty_days: Vec<&String> = dates
            .iter()
            .filter(|date| !grouped.contains_key(date.as_str()))
            .collect();
        if !empty_days.is_empty() {
            warnings.push(format!(
                "Sin datos de marea para: {}.",
                empty_days
                    .iter()
                    .map(|date| date.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !portus_available && !grouped.is_empty() {
            warnings.push(
                "Mareas de referencia de la IHM (Puertos del Estado no responde).".to_string(),
            );
        }
    }

    TideForecastResult {
        events_by_date: grouped,
        warnings,
    }
}

/// Genera la ventana de fechas locales `YYYY-MM-DD` a cubrir.
pub fn forecast_date_window(start_date_iso: &str, days: u32) -> Result<Vec<String>, String> {
    (0..days)
        .map(|index| add_days_to_date_iso(start_date_iso, index as i64))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(dates: &[&str]) -> HashSet<String> {
        dates.iter().map(|date| date.to_string()).collect()
    }

    #[test]
    fn parsea_extremos_de_portus() {
        let body = r#"[
            {
                "fecha": "2026-12-13 03:00:00.0",
                "datos": [
                    {"nombreParametro": "indicador", "valor": "1"},
                    {"nombreParametro": "nivel", "valor": "2.35"}
                ]
            },
            {
                "fecha": "2026-12-13 09:20:00.0",
                "datos": [
                    {"nombreParametro": "indicador", "valor": "0.0"},
                    {"nombreParametro": "nivel", "valor": "0.42"}
                ]
            },
            {
                "fecha": "2026-12-13 15:00:00.0",
                "datos": [
                    {"nombreParametro": "indicador", "valor": "2"},
                    {"nombreParametro": "nivel", "valor": "1.00"}
                ]
            }
        ]"#;

        let samples: Vec<PortusSample> = serde_json::from_str(body).unwrap();
        let events = parse_portus_extremes(&samples);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, TideKind::Pleamar);
        assert_eq!(events[0].height_m, 2.35);
        assert_eq!(events[0].source, TideSource::Portus);
        assert_eq!(events[1].kind, TideKind::Bajamar);
        // Indicador desconocido ("2") se descarta.
        assert_eq!(events[1].utc.strftime("%H:%M").to_string(), "09:20");
    }

    #[test]
    fn la_serie_horaria_corta_no_produce_eventos() {
        let body = r#"[
            {"fecha": "2026-12-13 00:00:00.0", "datos": [{"nombreParametro": "Marea (m)", "valor": "1.0"}]},
            {"fecha": "2026-12-13 01:00:00.0", "datos": [{"nombreParametro": "Marea (m)", "valor": "1.2"}]}
        ]"#;

        let samples: Vec<PortusSample> = serde_json::from_str(body).unwrap();
        assert!(extrema_from_hourly_series(&samples).is_empty());
    }

    #[test]
    fn detecta_extremos_horarios_con_refinamiento_parabolico() {
        // 9 muestras horarias: bajamar en el índice 2 y pleamar en el 5.
        let levels = [1.0, 0.5, 0.2, 0.6, 1.2, 1.8, 1.4, 0.9, 0.5];
        let mut samples = Vec::new();
        for (index, level) in levels.iter().enumerate() {
            samples.push(PortusSample {
                fecha: Some(format!("2026-12-13 {:02}:00:00.0", index)),
                datos: Some(vec![PortusParam {
                    nombre_parametro: Some("Marea (m)".to_string()),
                    valor: Some(level.to_string()),
                }]),
            });
        }

        let events = extrema_from_hourly_series(&samples);
        assert_eq!(events.len(), 2);

        let trough = &events[0];
        assert_eq!(trough.kind, TideKind::Bajamar);
        assert_eq!(trough.height_m, 0.2);
        // Refinamiento: offset = 0.5*(0.5-0.6)/0.7 ≈ -0.0714, multiplicado por
        // la media pasada (30 min) → 02:00 - 2.14 min = 01:57:51 → 01:57.
        assert_eq!(trough.utc.strftime("%H:%M").to_string(), "01:57");

        let peak = &events[1];
        assert_eq!(peak.kind, TideKind::Pleamar);
        assert_eq!(peak.height_m, 1.8);
        // Refinamiento: offset = 0.5*(1.2-1.4)/(-1.0) = +0.1 → 05:00 + 3 min.
        assert_eq!(peak.utc.strftime("%H:%M").to_string(), "05:03");
    }

    #[test]
    fn parsea_la_serie_de_la_ihm() {
        let body = r#"{
            "mareas": {
                "datos": {
                    "marea": [
                        {"fecha": "2026-12-14", "hora": "3:20", "altura": "1.85", "tipo": "pleamar"},
                        {"fecha": "2026-12-14", "hora": "9:45", "altura": "0.30", "tipo": "bajamar"},
                        {"fecha": "2026-12-14", "hora": "16:10", "altura": "1.70", "tipo": "llena"}
                    ]
                }
            }
        }"#;

        let parsed: IhmResponse = serde_json::from_str(body).unwrap();
        let items = parsed.mareas.unwrap().datos.unwrap().marea.unwrap();
        let events = parse_ihm_series(&items);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, TideKind::Pleamar);
        assert_eq!(events[0].height_m, 1.85);
        assert_eq!(events[0].source, TideSource::Ihm);
        // Tipo desconocido ("llena") se descarta.
        assert_eq!(events[1].utc.strftime("%H:%M").to_string(), "09:45");
    }

    #[test]
    fn deduplica_eventos_cercanos_de_la_misma_clase() {
        let utc = |hour: u32| {
            format!("2026-12-13T{hour:02}:00:00Z")
                .parse::<Timestamp>()
                .unwrap()
        };
        let event = |hour: u32| TimedEvent {
            kind: TideKind::Pleamar,
            utc: utc(hour),
            height_m: 1.5,
            source: TideSource::Portus,
        };

        let mut target = vec![event(3)];
        // Dentro de la ventana (60 min): duplicado, se descarta.
        merge_events(&mut target, &[event(4)]);
        // Fuera de la ventana (100 min): se conserva.
        merge_events(&mut target, &[event(5)]);
        // Otra clase a la misma hora: no es duplicado.
        let mut other_kind = vec![TimedEvent {
            kind: TideKind::Bajamar,
            utc: utc(3),
            height_m: 0.4,
            source: TideSource::Ihm,
        }];
        merge_events(&mut other_kind, &[event(3)]);

        assert_eq!(target.len(), 2);
        assert_eq!(other_kind.len(), 2);
    }

    #[test]
    fn agrupa_por_fecha_local_y_descarta_lo_que_no_se_pide() {
        let utc = |iso: &str| iso.parse::<Timestamp>().unwrap();
        let event = |instant: Timestamp, kind: TideKind| TimedEvent {
            kind,
            utc: instant,
            height_m: 1.0,
            source: TideSource::Portus,
        };

        let events = vec![
            event(utc("2026-12-13T23:30:00Z"), TideKind::Pleamar),
            event(utc("2026-12-13T05:00:00Z"), TideKind::Bajamar),
            // Febrero: no está en las fechas pedidas y se descarta.
            event(utc("2026-02-01T12:00:00Z"), TideKind::Pleamar),
        ];

        let grouped = group_by_local_date(&events, &wanted(&["2026-12-13"]));
        assert_eq!(grouped.len(), 1);

        let day = &grouped["2026-12-13"];
        assert_eq!(day.len(), 2);
        // Orden cronológico manda sobre el orden de llegada.
        assert_eq!(day[0].time, "05:00");
        assert_eq!(day[0].kind, TideKind::Bajamar);
        assert_eq!(day[1].time, "23:30");
        assert_eq!(day[1].local_iso, "2026-12-13T23:30");
    }

    #[test]
    fn el_evento_publico_usa_camel_case_del_contrato() {
        let instant = "2026-12-13T09:05:00Z".parse::<Timestamp>().unwrap();
        let event = to_public_event(&TimedEvent {
            kind: TideKind::Pleamar,
            utc: instant,
            height_m: 1.8497,
            source: TideSource::Ihm,
        });

        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["kind"], "pleamar");
        assert_eq!(json["time"], "09:05");
        assert_eq!(json["localIso"], "2026-12-13T09:05");
        assert_eq!(json["heightM"], 1.85);
        assert_eq!(json["source"], "ihm");
    }

    #[test]
    fn los_meses_cubren_el_rango_de_fechas() {
        let dates = vec![
            "2026-12-29".to_string(),
            "2026-12-30".to_string(),
            "2027-01-01".to_string(),
        ];
        assert_eq!(months_for_dates(&dates), vec!["202612", "202701"]);
    }

    #[test]
    fn la_ventana_de_fechas_empieza_hoy() {
        let window = forecast_date_window("2026-12-29", 3).unwrap();
        assert_eq!(window, vec!["2026-12-29", "2026-12-30", "2026-12-31"]);
        assert!(forecast_date_window("inválida", 1).is_err());
    }
}
