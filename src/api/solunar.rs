//! Períodos solunar e índice de actividad pesquera.
//!
//! Port fiel de `solunar.ts` de la app: teoría de John Alden Knight con
//! períodos mayores (±1 h alrededor de los tránsitos lunar) y menores
//! (±30 min en orto/ocaso lunar), y un índice 0–100 que combina la fase
//! lunar (máxima en luna nueva y llena) con la estabilidad barométrica.

use serde::Serialize;

use super::astronomy::{LunarDayEvents, format_local_hm, js_round};
use super::time::{add_days_to_date_iso, local_midnight_utc};
use super::weather::WeatherBlock;

/// Mitad del período mayor: ±1 hora alrededor del tránsito.
const MAJOR_HALF_MS: f64 = 60.0 * 60_000.0;

/// Mitad del período menor: ±30 minutos alrededor del orto/ocaso lunar.
const MINOR_HALF_MS: f64 = 30.0 * 60_000.0;

const WEATHER_WEIGHT: f64 = 0.4;
const PHASE_WEIGHT: f64 = 0.6;

/// Ancla de un período solunar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SolunarAnchor {
    TranseoSuperior,
    Nadir,
    OrtoLunar,
    OcasoLunar,
}

/// Clase del período: mayor (tránsitos) o menor (orto/ocaso lunar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SolunarKind {
    Major,
    Minor,
}

/// Período de actividad solunar (teoría de Knight).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SolunarPeriod {
    pub kind: SolunarKind,
    pub anchor: SolunarAnchor,
    /// Inicio del período en hora local `HH:MM`.
    pub start: String,
    /// Fin del período en hora local `HH:MM`.
    pub end: String,
    /// Centro del período en hora local `HH:MM`.
    pub center: String,
}

/// Períodos solunar e índice de actividad de un día.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaySolunar {
    pub periods: Vec<SolunarPeriod>,
    /// Índice de actividad pesquera normalizado (0–100).
    pub activity_index: i64,
}

/// Especificación interna de ancla: qué evento lunar la genera y su tamaño.
struct AnchorSpec {
    anchor: SolunarAnchor,
    kind: SolunarKind,
    center_ms: Option<f64>,
}

fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// Construye los períodos alrededor de las anclas, recortados al día local
/// y ordenados por hora de inicio (las cadenas `HH:MM` ordenan igual que
/// byte a byte, igual que `localeCompare` en este alfabeto).
fn build_periods(anchors: &[AnchorSpec], date_iso: &str) -> Result<Vec<SolunarPeriod>, String> {
    let day_start = local_midnight_utc(date_iso)?.as_millisecond() as f64;
    let day_end = local_midnight_utc(&add_days_to_date_iso(date_iso, 1)?)?.as_millisecond() as f64;

    let mut periods: Vec<SolunarPeriod> = Vec::new();

    for spec in anchors {
        let Some(center_ms) = spec.center_ms else {
            continue;
        };

        let half_window = if spec.kind == SolunarKind::Major {
            MAJOR_HALF_MS
        } else {
            MINOR_HALF_MS
        };
        let start_ms = day_start.max(center_ms - half_window);
        let end_ms = day_end.min(center_ms + half_window);
        if end_ms <= start_ms {
            continue;
        }

        periods.push(SolunarPeriod {
            kind: spec.kind,
            anchor: spec.anchor,
            start: format_local_hm(start_ms),
            end: format_local_hm(end_ms),
            center: format_local_hm(center_ms),
        });
    }

    periods.sort_by(|left, right| left.start.cmp(&right.start));
    Ok(periods)
}

/// Puntuación 0–1 de la fase lunar: máxima en luna nueva y llena, mínima en
/// cuartos. `phase_angle_deg` es el alongamiento (0 = nueva, 180 = llena).
fn phase_score(phase_angle_deg: f64) -> f64 {
    (1.0 + (phase_angle_deg * std::f64::consts::PI / 90.0).cos()) / 2.0
}

/// Puntuación 0–1 de la estabilidad atmosférica: premia poca oscilación
/// barométrica dentro del día y tendencia plana respecto al día anterior.
fn pressure_stability(weather: &WeatherBlock, previous_mean_hpa: Option<f64>) -> f64 {
    let range_hpa = (weather.pressure_max_hpa - weather.pressure_min_hpa).max(0.0);
    let range_score = clamp01(1.0 - (range_hpa - 1.0) / 7.0);

    let trend_score = match previous_mean_hpa {
        None => 0.5,
        Some(previous) => clamp01(1.0 - (weather.pressure_mean_hpa - previous).abs() / 6.0),
    };

    0.6 * range_score + 0.4 * trend_score
}

/// Índice de actividad pesquera 0–100 para un día concreto.
pub fn compute_activity_index(
    weather: &WeatherBlock,
    previous_mean_hpa: Option<f64>,
    phase_angle_deg: f64,
) -> i64 {
    let score = PHASE_WEIGHT * phase_score(phase_angle_deg)
        + WEATHER_WEIGHT * pressure_stability(weather, previous_mean_hpa);
    js_round(clamp01(score) * 100.0) as i64
}

/// Períodos solunar e índice de actividad de un día.
pub fn compute_solunar_day(
    lunar: &LunarDayEvents,
    date_iso: &str,
    weather: &WeatherBlock,
    previous_mean_hpa: Option<f64>,
    phase_angle_deg: f64,
) -> Result<DaySolunar, String> {
    let anchors = [
        AnchorSpec {
            anchor: SolunarAnchor::TranseoSuperior,
            kind: SolunarKind::Major,
            center_ms: lunar.upper_transit_ms,
        },
        AnchorSpec {
            anchor: SolunarAnchor::Nadir,
            kind: SolunarKind::Major,
            center_ms: lunar.lower_transit_ms,
        },
        AnchorSpec {
            anchor: SolunarAnchor::OrtoLunar,
            kind: SolunarKind::Minor,
            center_ms: lunar.moonrise_ms,
        },
        AnchorSpec {
            anchor: SolunarAnchor::OcasoLunar,
            kind: SolunarKind::Minor,
            center_ms: lunar.moonset_ms,
        },
    ];

    Ok(DaySolunar {
        periods: build_periods(&anchors, date_iso)?,
        activity_index: compute_activity_index(weather, previous_mean_hpa, phase_angle_deg),
    })
}

#[cfg(test)]
mod tests {
    use super::super::astronomy::{compute_lunar_events, moon_phase_at};
    use super::super::time::local_day_bounds;
    use super::*;

    const LAS_PALMAS_LAT: f64 = 28.1236;
    const LAS_PALMAS_LON: f64 = -15.4363;

    fn weather_block(mean: f64, max: f64, min: f64) -> WeatherBlock {
        WeatherBlock {
            temp_max_c: 0.0,
            temp_min_c: 0.0,
            weather_code: 0,
            condition_label: String::new(),
            icon: String::new(),
            pressure_mean_hpa: mean,
            pressure_max_hpa: max,
            pressure_min_hpa: min,
        }
    }

    /// Evento lunar y fase dorados del 13/12/2026 en Las Palmas (referencia JS).
    fn golden_lunar_dec13() -> LunarDayEvents {
        compute_lunar_events("2026-12-13", LAS_PALMAS_LAT, LAS_PALMAS_LON).unwrap()
    }

    fn golden_phase_dec13() -> f64 {
        let midnight = local_day_bounds("2026-12-13").unwrap().0.as_millisecond() as f64;
        moon_phase_at(midnight + 12.0 * 3_600_000.0).phase_angle_deg
    }

    #[test]
    fn periodos_solunar_dorados_con_estabilidad() {
        let lunar = golden_lunar_dec13();
        let phase = golden_phase_dec13();
        let day = compute_solunar_day(
            &lunar,
            "2026-12-13",
            &weather_block(1018.0, 1020.0, 1015.0),
            Some(1017.0),
            phase,
        )
        .unwrap();

        let times: Vec<(&str, &str, &str)> = day
            .periods
            .iter()
            .map(|p| (p.start.as_str(), p.end.as_str(), p.center.as_str()))
            .collect();
        // Orden por inicio: nadir, orto-lunar, transeo-superior, ocaso-lunar.
        assert_eq!(
            times,
            vec![
                ("03:08", "05:08", "04:08"),
                ("10:34", "11:34", "11:04"),
                ("15:31", "17:31", "16:31"),
                ("21:32", "22:32", "22:02"),
            ]
        );
        assert_eq!(day.periods[0].anchor, SolunarAnchor::Nadir);
        assert_eq!(day.periods[0].kind, SolunarKind::Major);
        assert_eq!(day.periods[1].anchor, SolunarAnchor::OrtoLunar);
        assert_eq!(day.periods[1].kind, SolunarKind::Minor);
        assert_eq!(day.activity_index, 50);
    }

    #[test]
    fn periodos_solunar_dorados_sin_dia_anterior() {
        let lunar = golden_lunar_dec13();
        let phase = golden_phase_dec13();
        let day = compute_solunar_day(
            &lunar,
            "2026-12-13",
            &weather_block(1005.0, 1012.0, 998.0),
            None,
            phase,
        )
        .unwrap();

        assert_eq!(day.periods.len(), 4);
        assert_eq!(
            day.periods[0].start, "03:08",
            "los períodos no dependen del tiempo atmosférico"
        );
        assert_eq!(day.activity_index, 35);
    }

    #[test]
    fn indices_extremos_de_fase() {
        // Luna nueva (0°) y llena (180°) dan la puntuación máxima de fase.
        assert!((phase_score(0.0) - 1.0).abs() < 1e-12);
        assert!((phase_score(180.0) - 1.0).abs() < 1e-12);
        // Cuarto (90°) da la mínima.
        assert!(phase_score(90.0).abs() < 1e-12);
    }

    #[test]
    fn estabilidad_barometrica_con_tendencia_plana() {
        // Rango 4 hPa y tendencia plana: 0.6·(1-3/7) + 0.4·1 = 0.7714…
        let stability = pressure_stability(&weather_block(1010.0, 1012.0, 1008.0), Some(1010.0));
        assert!((stability - (0.6 * (1.0 - 3.0 / 7.0) + 0.4)).abs() < 1e-12);
    }
}
