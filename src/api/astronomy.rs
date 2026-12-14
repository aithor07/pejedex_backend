//! Motor astronómico: posiciones del Sol y la Luna, ortos, ocasos, tránsitos
//! y fase lunar.
//!
//! Port fiel de `astronomy.ts` de la app (algoritmos de Jean Meeus, *Astronomical
//! Algorithms*: cap. 25 para el Sol, cap. 47 para la Luna y cap. 12 para el
//! tiempo sidéreo, truncados a los términos dominantes). Los instantes se
//! manejan internamente como milisegundos `f64`: la bisección produce valores
//! fraccionarios (igual que en JS) y se truncan a enteros al terminar, tal como
//! hace el constructor `Date` de JavaScript al formatear.

/// Grados a radián.
const DEG: f64 = std::f64::consts::PI / 180.0;

/// Día juliano del epoch Unix (1970-01-01T00:00:00Z).
const JD_UNIX_EPOCH: f64 = 2_440_587.5;

/// Día juliano de la epoch J2000 (2000-01-01T12:00:00TT).
const JD_J2000: f64 = 2_451_545.0;

/// Umbral de depresión solar para orto/ocaso (refracción + semidiámetro).
const SUN_HORIZON_DEG: f64 = -0.833;

/// Umbral de altitud lunar para orto/ocaso (parallax horizontal medio).
const MOON_HORIZON_DEG: f64 = 0.125;

/// Paso de muestreo de la búsqueda de eventos (5 minutos).
const SEARCH_STEP_MS: i64 = 5 * 60_000;

/// Pasos de refinamiento por bisección.
const BISECTION_STEPS: u32 = 48;

/// Redondeo fiel a `Math.round` de JS: entero más cercano, con empates
/// (fracción exactamente 0.5) siempre hacia arriba. Es exactamente
/// `floor(value + 0.5)`, la formulación de la especificación ECMA-262.
pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn sin_deg(degrees: f64) -> f64 {
    (degrees * DEG).sin()
}

fn cos_deg(degrees: f64) -> f64 {
    (degrees * DEG).cos()
}

fn asin_deg(value: f64) -> f64 {
    value.asin() / DEG
}

fn atan2_deg(y: f64, x: f64) -> f64 {
    y.atan2(x) / DEG
}

fn acos_deg(value: f64) -> f64 {
    value.clamp(-1.0, 1.0).acos() / DEG
}

/// Normaliza a `[0, 360)`; el resto conserva el signo del dividendo (igual
/// que `%` de JS).
fn norm360(degrees: f64) -> f64 {
    let remainder = degrees % 360.0;
    if remainder < 0.0 {
        remainder + 360.0
    } else {
        remainder
    }
}

/// Normaliza a `(-180, 180]`.
fn wrap180(degrees: f64) -> f64 {
    let normalized = norm360(degrees);
    if normalized > 180.0 {
        normalized - 360.0
    } else {
        normalized
    }
}

/// Día juliano a partir de milisegundos Unix (admiten fracción).
fn to_julian_day(utc_ms: f64) -> f64 {
    utc_ms / 86_400_000.0 + JD_UNIX_EPOCH
}

/// Siglos julianos desde J2000.
fn centuries(jd: f64) -> f64 {
    (jd - JD_J2000) / 36525.0
}

/// Tiempo sidéreo medio de Greenwich en grados (Meeus 12.4, truncado).
fn gmst_deg(jd: f64) -> f64 {
    let t = centuries(jd);
    let degrees = 280.46061837 + 360.98564736629 * (jd - JD_J2000) + 0.000387933 * t * t
        - (t * t * t) / 38710000.0;
    norm360(degrees)
}

/// Obliclicuidad de la eclíptica en grados (Meeus 22.3, truncada).
fn obliquity_deg(t: f64) -> f64 {
    let mean_seconds = 21.448 - 46.815 * t - 0.00059 * t * t + 0.001813 * t * t * t;
    let mean = 23.0 + 26.0 / 60.0 + mean_seconds / 3600.0;
    let omega = 125.04 - 1934.136 * t;
    mean + 0.00256 * cos_deg(omega)
}

/// Coordenadas ecuatoriales de un cuerpo: longitud/latitud de eclíptica y
/// ascensión recta/declinación.
#[derive(Debug, Clone, Copy)]
pub struct BodyCoords {
    pub lon_deg: f64,
    pub lat_deg: f64,
    pub ra_deg: f64,
    pub dec_deg: f64,
}

/// Posición del Sol (Meeus cap. 25, términos dominantes). `utc_ms` puede ser
/// fraccionario (salida de la bisección).
pub fn sun_coords(utc_ms: f64) -> BodyCoords {
    let jd = to_julian_day(utc_ms);
    let t = centuries(jd);

    let mean_longitude = 280.46646 + 36000.76983 * t + 0.0003032 * t * t;
    let mean_anomaly = 357.52911 + 35999.05029 * t - 0.0001537 * t * t;

    let equation_center = (1.914602 - 0.004817 * t - 0.000014 * t * t) * sin_deg(mean_anomaly)
        + (0.019993 - 0.000101 * t) * sin_deg(2.0 * mean_anomaly)
        + 0.000289 * sin_deg(3.0 * mean_anomaly);

    let true_longitude = mean_longitude + equation_center;

    let omega = 125.04 - 1934.136 * t;
    let apparent_longitude = true_longitude - 0.00569 - 0.00478 * sin_deg(omega);
    let obliquity = obliquity_deg(t);

    let ra_deg = norm360(atan2_deg(
        cos_deg(obliquity) * sin_deg(apparent_longitude),
        cos_deg(apparent_longitude),
    ));
    let dec_deg = asin_deg(sin_deg(obliquity) * sin_deg(apparent_longitude));

    BodyCoords {
        lon_deg: norm360(apparent_longitude),
        lat_deg: 0.0,
        ra_deg,
        dec_deg,
    }
}

/// Término del desarrollo lunar de Meeus: coeficiente (en microgrados) y
/// múltiplos de D (elongación media), M (anomalía solar), M' (anomalía lunar),
/// F (argumento de la latitud) y la potencia de la excentricidad.
type MoonTerm = (f64, i64, i64, i64, i64, i64);

/// Términos dominantes de la longitud lunar (Meeus 47.5, truncados).
const MOON_LONGITUDE_TERMS: &[MoonTerm] = &[
    (6288774.0, 0, 0, 1, 0, 0),
    (1274027.0, 2, 0, -1, 0, 0),
    (658314.0, 2, 0, 0, 0, 0),
    (213618.0, 0, 0, 2, 0, 0),
    (-185116.0, 0, 1, 0, 0, 1),
    (-114332.0, 0, 0, 0, 2, 0),
    (58793.0, 2, 0, -2, 0, 0),
    (57066.0, 2, -1, -1, 0, 1),
    (53322.0, 2, 0, 1, 0, 0),
    (45758.0, 2, -1, 0, 0, 1),
    (-40923.0, 0, 1, -1, 0, 1),
    (-34720.0, 1, 0, 0, 0, 0),
    (-30383.0, 0, 1, 1, 0, 1),
    (15327.0, 2, 0, 0, -2, 0),
    (-12528.0, 0, 0, 1, 2, 0),
    (10980.0, 0, 0, 1, -2, 0),
    (10675.0, 4, 0, -1, 0, 0),
    (10034.0, 0, 0, 3, 0, 0),
    (8548.0, 4, 0, -2, 0, 0),
    (-7888.0, 2, 1, -1, 0, 1),
    (-6766.0, 2, 1, 0, 0, 1),
    (-5163.0, 1, 0, -1, 0, 0),
    (4987.0, 1, 1, 0, 0, 1),
    (4036.0, 2, -1, 1, 0, 1),
    (3994.0, 2, 0, 2, 0, 0),
    (3861.0, 4, 0, 0, 0, 0),
    (3665.0, 2, 0, -3, 0, 0),
];

/// Términos dominantes de la latitud lunar (Meeus 47.6, truncados).
const MOON_LATITUDE_TERMS: &[MoonTerm] = &[
    (5128122.0, 0, 0, 0, 1, 0),
    (280602.0, 2, 0, -1, 1, 0),
    (277693.0, 2, 0, 0, 1, 0),
    (173237.0, 0, 0, 1, 1, 0),
    (55413.0, 2, 0, -2, 1, 0),
    (46271.0, 2, -1, -1, 1, 1),
    (32573.0, 2, 0, 1, 1, 0),
    (17198.0, 0, 0, 2, 1, 0),
    (9266.0, 2, 0, -3, 1, 0),
    (8822.0, 0, 1, 0, 1, 1),
    (8216.0, 2, -1, -2, 1, 1),
    (4324.0, 2, 0, -1, -1, 0),
    (4200.0, 2, 1, 0, 1, 1),
    (-3359.0, 2, -1, -1, -1, 1),
    (2463.0, 2, -1, 1, 1, 1),
    (2211.0, 2, -1, 0, -1, 1),
    (2065.0, 0, 1, -1, 1, 1),
    (-1870.0, 2, -1, 1, -1, 1),
    (1828.0, 4, -1, -1, 1, 0),
    (-1794.0, 0, 1, 1, 1, 1),
];

/// Posición aparente de la Luna (Meeus, cap. 47, versión truncada).
pub fn moon_coords(utc_ms: f64) -> BodyCoords {
    let jd = to_julian_day(utc_ms);
    let t = centuries(jd);

    let mean_longitude = 218.3164477 + 481267.88123421 * t - 0.0015786 * t * t
        + t * t * t / 538841.0
        - t * t * t * t / 65194000.0;
    let mean_elongation = 297.8501921 + 445267.1114034 * t - 0.0018819 * t * t
        + t * t * t / 545868.0
        - t * t * t * t / 113065000.0;
    let sun_anomaly = 357.5291092 + 35999.0502909 * t - 0.0001536 * t * t + t * t * t / 24490000.0;
    let moon_anomaly = 134.9633964 + 477198.8675055 * t + 0.0087414 * t * t + t * t * t / 69699.0
        - t * t * t * t / 14712000.0;
    let argument_of_latitude =
        93.272095 + 483202.0175233 * t - 0.0036539 * t * t - t * t * t / 3526000.0
            + t * t * t * t / 863310000.0;

    let eccentricity = 1.0 - 0.002516 * t - 0.0000074 * t * t;

    let sum_terms = |terms: &[MoonTerm]| -> f64 {
        let mut total = 0.0;
        for &(coefficient, d, m, mp, f, e_power) in terms {
            let argument = d as f64 * mean_elongation
                + m as f64 * sun_anomaly
                + mp as f64 * moon_anomaly
                + f as f64 * argument_of_latitude;
            let e_factor = if e_power == 1 {
                eccentricity
            } else if e_power == 2 {
                eccentricity * eccentricity
            } else {
                1.0
            };
            total += coefficient * e_factor * sin_deg(argument);
        }
        total / 1e6
    };

    let longitude = norm360(mean_longitude + sum_terms(MOON_LONGITUDE_TERMS));
    let latitude = sum_terms(MOON_LATITUDE_TERMS);
    let obliquity = obliquity_deg(t);

    // Eclíptico → ecuatorial (Meeus, cap. 13).
    let cos_beta_cos_lambda = cos_deg(latitude) * cos_deg(longitude);
    let cos_beta_sin_lambda = cos_deg(latitude) * sin_deg(longitude);
    let sin_beta = sin_deg(latitude);

    let x = cos_deg(obliquity) * cos_beta_sin_lambda - sin_deg(obliquity) * sin_beta;
    let y = cos_beta_cos_lambda;
    let z = sin_deg(obliquity) * cos_beta_sin_lambda + cos_deg(obliquity) * sin_beta;

    let ra_deg = norm360(atan2_deg(x, y));
    let dec_deg = asin_deg(z);

    BodyCoords {
        lon_deg: longitude,
        lat_deg: latitude,
        ra_deg,
        dec_deg,
    }
}

/// Ángulo horario local en grados, envuelto a (-180, 180].
fn hour_angle_deg(ra_deg: f64, longitude_deg: f64, utc_ms: f64) -> f64 {
    let lst = norm360(gmst_deg(to_julian_day(utc_ms)) + longitude_deg);
    wrap180(lst - ra_deg)
}

/// Altitud geocéntrica en grados (sin presión ni parallax).
fn altitude_deg(
    ra_deg: f64,
    dec_deg: f64,
    latitude_deg: f64,
    longitude_deg: f64,
    utc_ms: f64,
) -> f64 {
    let lst = norm360(gmst_deg(to_julian_day(utc_ms)) + longitude_deg);
    let hour_angle = wrap180(lst - ra_deg);
    let sine_altitude = sin_deg(latitude_deg) * sin_deg(dec_deg)
        + cos_deg(latitude_deg) * cos_deg(dec_deg) * cos_deg(hour_angle);
    asin_deg(sine_altitude)
}

/// Refinamiento por bisección de una raíz acotada por dos instantes.
/// Devuelve el instante fraccionario (igual que en JS: la bisección produce
/// valores no enteros que el formateo truncará al entero).
fn bisect(start_ms: f64, end_ms: f64, callback: &(dyn Fn(f64) -> f64 + Sync)) -> f64 {
    let mut low = start_ms;
    let mut high = end_ms;
    let mut f_low = callback(low);

    for _ in 0..BISECTION_STEPS {
        let mid = (low + high) / 2.0;
        let f_mid = callback(mid);
        if f_mid == 0.0 {
            return mid;
        }
        if (f_low < 0.0) == (f_mid < 0.0) {
            low = mid;
            f_low = f_mid;
        } else {
            high = mid;
        }
    }

    (low + high) / 2.0
}

/// Cruces del cuerpo con el umbral de horizonte ( orto y ocaso) en la ventana.
#[derive(Debug, Clone, Copy)]
pub struct HorizonCrossings {
    pub rise_ms: Option<f64>,
    pub set_ms: Option<f64>,
}

/// Busca orto y ocaso dentro de una ventana, muestreando cada 5 minutos.
fn find_horizon_crossings(
    start_ms: f64,
    end_ms: f64,
    threshold_deg: f64,
    altitude_at: &(dyn Fn(f64) -> f64 + Sync),
) -> HorizonCrossings {
    let mut rise_ms: Option<f64> = None;
    let mut set_ms: Option<f64> = None;

    let relative = |t: f64| altitude_at(t) - threshold_deg;
    let mut previous_time = start_ms;
    let mut previous_value = relative(previous_time);

    let mut time = start_ms + SEARCH_STEP_MS as f64;
    while time <= end_ms {
        let value = relative(time);

        if rise_ms.is_none() && previous_value < 0.0 && value >= 0.0 {
            rise_ms = Some(bisect(previous_time, time, &relative));
        }
        if set_ms.is_none() && previous_value > 0.0 && value <= 0.0 {
            set_ms = Some(bisect(previous_time, time, &relative));
        }

        previous_time = time;
        previous_value = value;

        if rise_ms.is_some() && set_ms.is_some() {
            break;
        }
        time += SEARCH_STEP_MS as f64;
    }

    HorizonCrossings { rise_ms, set_ms }
}

/// Tránsitos del cuerpo: superior (ángulo horario cruzando 0) e inferior
/// (cruce de la rama ±180°).
#[derive(Debug, Clone, Copy)]
pub struct Transits {
    pub upper_ms: Option<f64>,
    pub lower_ms: Option<f64>,
}

/// Busca tránsito superior e inferior dentro de la ventana indicada. Las
/// guardas de ±300° descartan saltos artificiales de la rama del ángulo
/// horario (p. ej. de +179° a -179° sin cruce real).
fn find_transits(
    start_ms: f64,
    end_ms: f64,
    hour_angle_at: &(dyn Fn(f64) -> f64 + Sync),
) -> Transits {
    let mut upper_ms: Option<f64> = None;
    let mut lower_ms: Option<f64> = None;

    let mut previous_time = start_ms;
    let mut previous_angle = hour_angle_at(previous_time);

    let mut time = start_ms + SEARCH_STEP_MS as f64;
    while time <= end_ms {
        let angle = hour_angle_at(time);

        if upper_ms.is_none()
            && previous_angle < 0.0
            && angle >= 0.0
            && angle - previous_angle < 300.0
        {
            upper_ms = Some(bisect(previous_time, time, hour_angle_at));
        }
        if lower_ms.is_none()
            && previous_angle > 0.0
            && angle <= 0.0
            && previous_angle - angle > 300.0
        {
            // El cruce inferior se busca sobre la rama desplazada: el cero de
            // `wrap180(H - 180)` equivale al cruce de ±180° de H.
            lower_ms = Some(bisect(
                previous_time,
                time,
                &(|t| wrap180(hour_angle_at(t) - 180.0)),
            ));
        }

        previous_time = time;
        previous_angle = angle;

        if upper_ms.is_some() && lower_ms.is_some() {
            break;
        }
        time += SEARCH_STEP_MS as f64;
    }

    Transits { upper_ms, lower_ms }
}

use jiff::Timestamp;

use super::time::{local_day_bounds, local_time_hm};

/// Orto, ocaso y tránsito solar para el día local indicado (ms Unix, pueden
/// ser fraccionarios: la salida de la bisección se trunca al formatear).
#[derive(Debug, Clone, Copy)]
pub struct SolarDayEvents {
    pub sunrise_ms: Option<f64>,
    pub sunset_ms: Option<f64>,
    /// Tránsito superior (paso por el meridiano superior). Solo lo usan los
    /// tests de astronomía; el panel expone `upper_transit_ms`/`lower_transit_ms`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub transit_ms: Option<f64>,
}

/// Orto, ocaso y tránsitos lunares para el día local indicado.
#[derive(Debug, Clone, Copy)]
pub struct LunarDayEvents {
    pub moonrise_ms: Option<f64>,
    pub moonset_ms: Option<f64>,
    pub upper_transit_ms: Option<f64>,
    pub lower_transit_ms: Option<f64>,
}

/// Orto, ocaso y tránsito solar para el día local indicado.
pub fn compute_solar_events(
    date_iso: &str,
    latitude_deg: f64,
    longitude_deg: f64,
) -> Result<SolarDayEvents, String> {
    let (start, end) = local_day_bounds(date_iso)?;
    let start_ms = start.as_millisecond() as f64;
    let end_ms = end.as_millisecond() as f64;

    let altitude = |t: f64| {
        let coords = sun_coords(t);
        altitude_deg(
            coords.ra_deg,
            coords.dec_deg,
            latitude_deg,
            longitude_deg,
            t,
        )
    };
    let hour_angle = |t: f64| hour_angle_deg(sun_coords(t).ra_deg, longitude_deg, t);

    let crossings = find_horizon_crossings(start_ms, end_ms, SUN_HORIZON_DEG, &altitude);
    let transits = find_transits(start_ms, end_ms, &hour_angle);

    Ok(SolarDayEvents {
        sunrise_ms: crossings.rise_ms,
        sunset_ms: crossings.set_ms,
        transit_ms: transits.upper_ms,
    })
}

/// Orto, ocaso y tránsitos lunares para el día local indicado.
pub fn compute_lunar_events(
    date_iso: &str,
    latitude_deg: f64,
    longitude_deg: f64,
) -> Result<LunarDayEvents, String> {
    let (start, end) = local_day_bounds(date_iso)?;
    let start_ms = start.as_millisecond() as f64;
    let end_ms = end.as_millisecond() as f64;

    let altitude = |t: f64| {
        let coords = moon_coords(t);
        altitude_deg(
            coords.ra_deg,
            coords.dec_deg,
            latitude_deg,
            longitude_deg,
            t,
        )
    };
    let hour_angle = |t: f64| hour_angle_deg(moon_coords(t).ra_deg, longitude_deg, t);

    let crossings = find_horizon_crossings(start_ms, end_ms, MOON_HORIZON_DEG, &altitude);
    let transits = find_transits(start_ms, end_ms, &hour_angle);

    Ok(LunarDayEvents {
        moonrise_ms: crossings.rise_ms,
        moonset_ms: crossings.set_ms,
        upper_transit_ms: transits.upper_ms,
        lower_transit_ms: transits.lower_ms,
    })
}

/// Nombre de la fase lunar según iluminación y sentido (umbral 45–55 = cuarto).
fn phase_name(illumination_pct: f64, waxing: bool) -> &'static str {
    if illumination_pct < 2.0 {
        "Luna nueva"
    } else if illumination_pct > 98.0 {
        "Luna llena"
    } else if (45.0..=55.0).contains(&illumination_pct) {
        if waxing {
            "Cuarto creciente"
        } else {
            "Cuarto menguante"
        }
    } else if illumination_pct < 50.0 {
        if waxing {
            "Luna creciente"
        } else {
            "Luna decreciente"
        }
    } else if waxing {
        "Luna gibosa creciente"
    } else {
        "Luna gibosa menguante"
    }
}

/// Fase lunar e iluminación en un instante concreto.
#[derive(Debug, Clone)]
pub struct MoonPhase {
    /// Ángulo de fase en grados (0 = luna nueva, 180 = luna llena), 1 decimal.
    pub phase_angle_deg: f64,
    /// Porcentaje de superficie iluminada (0–100), entero.
    pub illumination_pct: i64,
    pub waxing: bool,
    pub name: String,
}

/// Fase lunar e iluminación en un instante concreto (ms Unix).
pub fn moon_phase_at(utc_ms: f64) -> MoonPhase {
    let sun = sun_coords(utc_ms);
    let moon = moon_coords(utc_ms);

    // Alongamiento Sol–Luna visto desde la Tierra: 0° = luna nueva, 180° = llena.
    let elongation_deg = acos_deg(cos_deg(moon.lat_deg) * cos_deg(moon.lon_deg - sun.lon_deg));
    let illumination_pct = js_round(((1.0 - cos_deg(elongation_deg)) / 2.0) * 100.0) as i64;
    let waxing = norm360(moon.lon_deg - sun.lon_deg) < 180.0;

    MoonPhase {
        phase_angle_deg: js_round(elongation_deg * 10.0) / 10.0,
        illumination_pct,
        waxing,
        name: phase_name(illumination_pct as f64, waxing).to_string(),
    }
}

/// Formatea un instante (ms Unix, posiblemente fraccionario) como hora local
/// canaria `HH:MM`. La truncación del ms fraccionario hacia cero replica el
/// constructor `Date` de JavaScript al formatear.
pub fn format_local_hm(utc_ms: f64) -> String {
    let utc = Timestamp::from_millisecond(utc_ms as i64)
        .expect("instante dentro del rango representable de jiff");
    local_time_hm(utc)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAS_PALMAS_LAT: f64 = 28.1236;
    const LAS_PALMAS_LON: f64 = -15.4363;

    fn hm(ms: Option<f64>) -> Option<String> {
        ms.map(format_local_hm)
    }

    #[test]
    fn limites_del_dia_local_coinciden_con_la_referencia() {
        let (start, _) = local_day_bounds("2026-12-13").unwrap();
        assert_eq!(start.as_millisecond(), 1_797_120_000_000);
        let (start29, _) = local_day_bounds("2026-03-29").unwrap();
        assert_eq!(start29.as_millisecond(), 1_774_742_400_000);
    }

    #[test]
    fn eventos_solares_dorados_las_palmas() {
        let events = compute_solar_events("2026-12-13", LAS_PALMAS_LAT, LAS_PALMAS_LON).unwrap();
        assert_eq!(hm(events.sunrise_ms).as_deref(), Some("07:44"));
        assert_eq!(hm(events.sunset_ms).as_deref(), Some("18:07"));
        assert_eq!(hm(events.transit_ms).as_deref(), Some("12:55"));

        let mar29 = compute_solar_events("2026-03-29", LAS_PALMAS_LAT, LAS_PALMAS_LON).unwrap();
        assert_eq!(hm(mar29.sunrise_ms).as_deref(), Some("07:55"));
        assert_eq!(hm(mar29.sunset_ms).as_deref(), Some("20:17"));
        assert_eq!(hm(mar29.transit_ms).as_deref(), Some("14:06"));
    }

    #[test]
    fn eventos_lunares_dorados_las_palmas() {
        let lunar = compute_lunar_events("2026-12-13", LAS_PALMAS_LAT, LAS_PALMAS_LON).unwrap();
        assert_eq!(hm(lunar.moonrise_ms).as_deref(), Some("11:04"));
        assert_eq!(hm(lunar.moonset_ms).as_deref(), Some("22:02"));
        assert_eq!(hm(lunar.upper_transit_ms).as_deref(), Some("16:31"));
        assert_eq!(hm(lunar.lower_transit_ms).as_deref(), Some("04:08"));

        let mar29 = compute_lunar_events("2026-03-29", LAS_PALMAS_LAT, LAS_PALMAS_LON).unwrap();
        assert_eq!(hm(mar29.moonrise_ms).as_deref(), Some("17:07"));
        assert_eq!(hm(mar29.moonset_ms).as_deref(), Some("05:48"));
        assert_eq!(hm(mar29.upper_transit_ms).as_deref(), Some("23:48"));
        assert_eq!(hm(mar29.lower_transit_ms).as_deref(), Some("11:25"));
    }

    #[test]
    fn fase_lunar_dorada_las_palmas() {
        // La app evalúa la fase a mediodía local: medianoche UTC + 12 h.
        let midnight = local_day_bounds("2026-12-13").unwrap().0.as_millisecond() as f64;
        let phase = moon_phase_at(midnight + 12.0 * 3_600_000.0);
        assert!((phase.phase_angle_deg - 48.3).abs() < 0.05);
        assert_eq!(phase.illumination_pct, 17);
        assert!(phase.waxing);
        assert_eq!(phase.name, "Luna creciente");

        let midnight29 = local_day_bounds("2026-03-29").unwrap().0.as_millisecond() as f64;
        let phase29 = moon_phase_at(midnight29 + 12.0 * 3_600_000.0);
        assert!((phase29.phase_angle_deg - 137.0).abs() < 0.05);
        assert_eq!(phase29.illumination_pct, 87);
        assert!(phase29.waxing);
        assert_eq!(phase29.name, "Luna gibosa creciente");
    }

    #[test]
    fn js_round_empata_hacia_arriba() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(2.4999999999), 2.0);
    }
}
