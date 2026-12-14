//! Utilidades de fecha y hora para el huso `Atlantic/Canary`.
//!
//! Port fiel de `time.ts` de la app. La zona `Atlantic/Canary` se resuelve
//! con la tzdb de jiff, que va **empaquetada en el binario** (`tzdb-bundle-
//! always`): el contenedor no necesita `/usr/share/zoneinfo` ni `tzdata`.
//!
//! Al usar la zona IANA, los cambios de hora, los días de 23/25 horas y la
//! desambiguación de instantes locales salen de la base de datos oficial en
//! vez de una regla calculada a mano. Para las fechas que maneja el backend
//! (hoy y los próximos días) el resultado es el mismo que el de la app.

use std::sync::OnceLock;

#[cfg(test)]
use jiff::SignedDuration;
use jiff::civil::Weekday;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, civil};

/// Zona de Canarias, cargada una sola vez desde la tzdb empaquetada.
fn canary_tz() -> &'static TimeZone {
    static CANARY: OnceLock<TimeZone> = OnceLock::new();
    CANARY.get_or_init(|| {
        TimeZone::get("Atlantic/Canary").expect("la tzdb empaquetada debe incluir Atlantic/Canary")
    })
}

/// Nombres de día en español (largo y abreviado), indexados con domingo = 0,
/// igual que `getUTCDay()` en JS.
const DAY_NAMES_LONG: [&str; 7] = [
    "domingo",
    "lunes",
    "martes",
    "miércoles",
    "jueves",
    "viernes",
    "sábado",
];

const DAY_NAMES_SHORT: [&str; 7] = ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"];

/// Desfase UTC del huso `Atlantic/Canary` para un instante UTC concreto.
/// Solo lo usan los tests: el resto del módulo trabaja con `ZonedDateTime`.
#[cfg(test)]
pub fn canary_offset(utc: Timestamp) -> SignedDuration {
    SignedDuration::from_secs(i64::from(canary_tz().to_offset(utc).seconds()))
}

/// Índice del día con domingo = 0, equivalente a `getUTCDay()` de JS.
fn sunday_zero_offset(weekday: Weekday) -> i64 {
    // El enum va de lunes (1) a domingo (7).
    i64::from(weekday as u8 % 7)
}

/// `YYYY-MM-DD` del día local de Canarias para un instante UTC.
pub fn local_date_iso(utc: Timestamp) -> String {
    utc.to_zoned_datetime(canary_tz().clone())
        .strftime("%Y-%m-%d")
        .to_string()
}

/// Hora local canaria `HH:MM` de un instante UTC.
pub fn local_time_hm(utc: Timestamp) -> String {
    utc.to_zoned_datetime(canary_tz().clone())
        .strftime("%H:%M")
        .to_string()
}

/// Marca local `YYYY-MM-DDTHH:mm` de un instante UTC (clave por día+hora).
pub fn local_date_time_iso(utc: Timestamp) -> String {
    format!("{}T{}", local_date_iso(utc), local_time_hm(utc))
}

/// Fecha local canaria en curso.
pub fn today_canary_iso(now: Timestamp) -> String {
    local_date_iso(now)
}

/// Suma días a una fecha `YYYY-MM-DD` con aritmética de calendario.
pub fn add_days_to_date_iso(date_iso: &str, days: i64) -> Result<String, String> {
    let date = parse_date_iso(date_iso)?;
    let shifted = date
        .checked_add(Span::new().days(days))
        .map_err(|_| format!("Fecha fuera de rango: \"{date_iso}\""))?;
    Ok(shifted.strftime("%Y-%m-%d").to_string())
}

/// Instante UTC de la medianoche local (00:00) de la fecha indicada.
///
/// La conversión la resuelve la tzdb de Canarias. En los días de cambio de
/// hora la medianoche local es inequívoca (el cambio ocurre a las 01:00 UTC),
/// pero si alguna vez no lo fuera, jiff aplica su desambiguación compatible.
pub fn local_midnight_utc(date_iso: &str) -> Result<Timestamp, String> {
    let date = parse_date_iso(date_iso)?;
    let zoned = date
        .at(0, 0, 0, 0)
        .to_zoned_datetime(canary_tz().clone())
        .map_err(|error| {
            format!("No se pudo resolver la medianoche local de \"{date_iso}\": {error}")
        })?;
    Ok(zoned.timestamp())
}

/// Límites `[inicio, fin)` en UTC del día local de Canarias indicado.
///
/// En el día del cambio de horario el día local puede durar 23 o 25 horas
/// reales; los cálculos astronomicos deben respetar esos límites.
pub fn local_day_bounds(date_iso: &str) -> Result<(Timestamp, Timestamp), String> {
    let start = local_midnight_utc(date_iso)?;
    let end = local_midnight_utc(&add_days_to_date_iso(date_iso, 1)?)?;
    Ok((start, end))
}

/// Nombre del día en español (largo y abreviado) para una fecha `YYYY-MM-DD`.
pub fn day_name_es(date_iso: &str) -> Result<(String, String), String> {
    let date = parse_date_iso(date_iso)?;
    let index = sunday_zero_offset(date.weekday()) as usize;
    Ok((
        DAY_NAMES_LONG[index].to_string(),
        DAY_NAMES_SHORT[index].to_string(),
    ))
}

fn parse_date_iso(date_iso: &str) -> Result<civil::Date, String> {
    date_iso
        .parse::<civil::Date>()
        .map_err(|_| format!("Fecha inválida: \"{date_iso}\" (se esperaba YYYY-MM-DD)"))
}

/// Parsea un timestamp de Puertos del Estado / IHM (`YYYY-MM-DD HH:MM:SS.s` o
/// ISO) interpretándolo como UTC. `None` si está vacío o no es válido.
pub fn parse_utc_timestamp(raw: &str) -> Option<Timestamp> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // El espacio separador se convierte en `T` (igual que la app).
    let normalized = trimmed.replacen(' ', "T", 1);

    // Con sufijo de zona horaria (Z o ±HH:MM), el parser ISO de jiff lo
    // interpreta directamente.
    if let Ok(parsed) = normalized.parse::<Timestamp>() {
        return Some(parsed);
    }
    // Sin zona horaria: se trata como UTC (la app le añade `Z`).
    if let Ok(parsed) = format!("{normalized}Z").parse::<Timestamp>() {
        return Some(parsed);
    }
    // Respaldo para timestamps sin segundos (raros en Portus/IHM).
    civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", &normalized)
        .ok()
        .or_else(|| civil::DateTime::strptime("%Y-%m-%dT%H:%M", &normalized).ok())
        .and_then(|value| value.to_zoned_datetime(TimeZone::UTC).ok())
        .map(|value| value.timestamp())
}

/// Combina `fecha` (`YYYY-MM-DD`) y `hora` (`HH:MM`) de la IHM en un instante
/// UTC. `None` si algún campo no tiene el formato esperado.
pub fn utc_instant_from_date_hour(date: &str, hour: &str) -> Option<Timestamp> {
    let parsed_date = date.trim().parse::<civil::Date>().ok()?;
    let mut parts = hour.trim().split(':');
    let hours: i8 = parts.next()?.parse().ok()?;
    let minutes: i8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None; // Coma extra: formato inválido.
    }
    let time = civil::Time::new(hours, minutes, 0, 0).ok()?;
    parsed_date
        .to_datetime(time)
        .to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|value| value.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(iso: &str) -> Timestamp {
        iso.parse().unwrap()
    }

    #[test]
    fn el_desfase_invierno_es_cero() {
        // Enero: sin horario de verano.
        assert_eq!(
            canary_offset(utc("2026-01-15T12:00:00Z")),
            SignedDuration::ZERO
        );
    }

    #[test]
    fn el_desfase_de_verano_es_una_hora() {
        // Julio: horario de verano europeo.
        assert_eq!(
            canary_offset(utc("2026-07-15T12:00:00Z")),
            SignedDuration::from_hours(1)
        );
    }

    #[test]
    fn los_bordes_del_horario_de_verano_son_correctos() {
        // 2026: último domingo de marzo = 29, de octubre = 25.
        assert_eq!(
            canary_offset(utc("2026-03-29T00:59:00Z")),
            SignedDuration::ZERO
        );
        assert_eq!(
            canary_offset(utc("2026-03-29T01:00:00Z")),
            SignedDuration::from_hours(1)
        );
        assert_eq!(
            canary_offset(utc("2026-10-25T00:59:00Z")),
            SignedDuration::from_hours(1)
        );
        assert_eq!(
            canary_offset(utc("2026-10-25T01:00:00Z")),
            SignedDuration::ZERO
        );
    }

    #[test]
    fn las_formas_locales_aplican_el_desfase() {
        // Invierno: 23:30 UTC son 23:30 locales, mismo día.
        let winter = utc("2026-01-15T23:30:00Z");
        assert_eq!(local_time_hm(winter), "23:30");
        assert_eq!(local_date_iso(winter), "2026-01-15");
        assert_eq!(local_date_time_iso(winter), "2026-01-15T23:30");

        // Verano: 23:30 UTC son 00:30 locales del día siguiente.
        let summer = utc("2026-07-15T23:30:00Z");
        assert_eq!(local_time_hm(summer), "00:30");
        assert_eq!(local_date_iso(summer), "2026-07-16");
    }

    #[test]
    fn parsea_timestamps_de_portus_y_ihm() {
        // Formato Portus con fracción de segundo, sin zona: se trata como UTC.
        let portus = parse_utc_timestamp("2026-12-13 10:30:00.0").unwrap();
        assert_eq!(portus.to_string(), "2026-12-13T10:30:00Z");

        // Ya con zona horaria.
        let with_z = parse_utc_timestamp("2026-12-13T10:30:00Z").unwrap();
        assert_eq!(with_z, portus);

        let with_offset = parse_utc_timestamp("2026-12-13T10:30:00+00:00").unwrap();
        assert_eq!(with_offset, portus);

        // Sin segundos (respaldo).
        let without_seconds = parse_utc_timestamp("2026-12-13 10:30").unwrap();
        assert_eq!(without_seconds, portus);
    }

    #[test]
    fn timestamps_invalidos_o_vacios_son_none() {
        assert_eq!(parse_utc_timestamp(""), None);
        assert_eq!(parse_utc_timestamp("   "), None);
        assert_eq!(parse_utc_timestamp("no soy fecha"), None);
    }

    #[test]
    fn combina_fecha_y_hora_de_la_ihm() {
        let instant = utc_instant_from_date_hour("2026-12-14", "03:20").unwrap();
        assert_eq!(instant.to_string(), "2026-12-14T03:20:00Z");

        // Hora de un dígito también es válida.
        let single_digit = utc_instant_from_date_hour("2026-12-14", "9:05").unwrap();
        assert_eq!(single_digit.strftime("%H:%M").to_string(), "09:05");

        assert_eq!(utc_instant_from_date_hour("2026-13-45", "03:20"), None);
        assert_eq!(utc_instant_from_date_hour("2026-12-14", "25:20"), None);
        assert_eq!(utc_instant_from_date_hour("2026-12-14", "3:20:1"), None);
    }

    #[test]
    fn suma_dias_con_aritmetica_de_calendario() {
        assert_eq!(add_days_to_date_iso("2026-12-29", 3).unwrap(), "2027-01-01");
        assert_eq!(
            add_days_to_date_iso("2026-03-01", -1).unwrap(),
            "2026-02-28"
        );
        assert!(add_days_to_date_iso("2026-13-45", 1).is_err());
    }

    #[test]
    fn nombres_de_dias_en_espanol() {
        // 2026-12-13 es domingo.
        assert_eq!(
            day_name_es("2026-12-13").unwrap(),
            ("domingo".to_string(), "dom".to_string())
        );
        assert_eq!(
            day_name_es("2026-12-14").unwrap(),
            ("lunes".to_string(), "lun".to_string())
        );
        assert!(day_name_es("inválida").is_err());
    }

    #[test]
    fn la_medianoche_local_respeta_el_horario_de_verano() {
        // Invierno: medianoche local = 00:00 UTC del mismo día.
        assert_eq!(
            local_midnight_utc("2026-01-15").unwrap(),
            utc("2026-01-15T00:00:00Z")
        );
        // Verano: medianoche local = 23:00 UTC del día anterior.
        assert_eq!(
            local_midnight_utc("2026-07-15").unwrap(),
            utc("2026-07-14T23:00:00Z")
        );
        // Día del cambio a verano (2026-03-29): el cambio es a las 01:00 UTC,
        // así que la medianoche local sigue siendo 00:00 UTC.
        assert_eq!(
            local_midnight_utc("2026-03-29").unwrap(),
            utc("2026-03-29T00:00:00Z")
        );
        // Día del cambio a invierno (2026-10-25): la medianoche local es
        // 23:00 UTC del día anterior (el reloj va una hora atrás a las 01:00).
        assert_eq!(
            local_midnight_utc("2026-10-25").unwrap(),
            utc("2026-10-24T23:00:00Z")
        );
        assert!(local_midnight_utc("inválida").is_err());
    }

    #[test]
    fn los_limites_del_dia_cubren_el_dia_local() {
        let (start, end) = local_day_bounds("2026-01-15").unwrap();
        assert_eq!(start, utc("2026-01-15T00:00:00Z"));
        assert_eq!(end, utc("2026-01-16T00:00:00Z"));

        // Día del cambio a verano: el día local dura solo 23 horas reales.
        let (start, end) = local_day_bounds("2026-03-29").unwrap();
        assert_eq!(start, utc("2026-03-29T00:00:00Z"));
        assert_eq!(end, utc("2026-03-29T23:00:00Z"));

        assert!(local_day_bounds("inválida").is_err());
    }
}
