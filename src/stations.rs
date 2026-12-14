//! Catálogo de estaciones mareográficas oficiales de Canarias y utilidades
//! geográficas (distancia ortodrómica y resolución de estación).
//!
//! Todo aquí es cálculo puro: sin red, sin base de datos y sin estado, por lo
//! que se puede verificar con tests unitarios. El `portus_id` es el
//! identificador de localidad de la API de Portus (Puertos del Estado /
//! REDMAR) y el `ihm_port_id` el equivalente en la API del Instituto
//! Hidrográfico de la Marina (IHM).

/// Punto de lectura geográfico en grados decimales
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoCoords {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TideStation {
    /// Identificador estable de la estación dentro de PejeDex.
    pub id: &'static str,
    /// Nombre visible de la estación.
    pub name: &'static str,
    pub island: &'static str,
    pub latitude: f64,
    pub longitude: f64,
    /// Identificador de localidad en la API de Portus (Puertos del Estado).
    pub portus_id: i32,
    /// Nombre de la localidad en Portus.
    pub portus_name: &'static str,
    /// Identificador de puerto en la API de mareas de la IHM.
    pub ihm_port_id: &'static str,
    /// Nota sobre el emplazamiento o la estación de referencia.
    pub note: Option<&'static str>,
}

/// Catálogo de estaciones mareográficas de Canarias, en orden de
/// declaración (el orden importa: en empates de distancia gana la primera).
pub const CANARY_TIDE_STATIONS: &[TideStation] = &[
    TideStation {
        id: "las-palmas",
        name: "Las Palmas de Gran Canaria",
        island: "Gran Canaria",
        latitude: 28.1499996,
        longitude: -15.4169998,
        portus_id: 14210,
        portus_name: "Las Palmas de Gran Canaria",
        ihm_port_id: "56",
        note: None,
    },
    TideStation {
        id: "santa-cruz-tenerife",
        name: "Santa Cruz de Tenerife",
        island: "Tenerife",
        latitude: 28.4689999,
        longitude: -16.2369995,
        portus_id: 14150,
        portus_name: "Santa Cruz de Tenerife",
        ihm_port_id: "60",
        note: None,
    },
    TideStation {
        id: "los-cristianos",
        name: "Los Cristianos",
        island: "Tenerife",
        latitude: 28.0499992,
        longitude: -16.7169991,
        portus_id: 14140,
        portus_name: "Los Cristianos (Tenerife Sur)",
        ihm_port_id: "63",
        note: None,
    },
    TideStation {
        id: "arrecife",
        name: "Arrecife",
        island: "Lanzarote",
        latitude: 28.9650002,
        longitude: -13.5340004,
        portus_id: 14230,
        portus_name: "Arrecife (Lanzarote)",
        ihm_port_id: "53",
        note: None,
    },
    TideStation {
        id: "puerto-del-rosario",
        name: "Puerto del Rosario",
        island: "Fuerteventura",
        latitude: 28.4960003,
        longitude: -13.8559999,
        portus_id: 14220,
        portus_name: "Puerto del Rosario (Fuerteventura)",
        ihm_port_id: "54",
        note: None,
    },
    TideStation {
        id: "santa-cruz-la-palma",
        name: "Santa Cruz de La Palma",
        island: "La Palma",
        latitude: 28.6749992,
        longitude: -17.7670002,
        portus_id: 14110,
        portus_name: "Santa Cruz de la Palma",
        ihm_port_id: "66",
        note: None,
    },
    TideStation {
        id: "san-sebastian-gomera",
        name: "San Sebastián de La Gomera",
        island: "La Gomera",
        latitude: 28.0869999,
        longitude: -17.1079998,
        portus_id: 14130,
        portus_name: "San Sebastian de la Gomera",
        ihm_port_id: "65",
        note: None,
    },
    TideStation {
        id: "la-restinga",
        name: "La Restinga",
        island: "El Hierro",
        latitude: 27.7547,
        longitude: -17.9962,
        portus_id: 14120,
        portus_name: "La Estaca (El Hierro)",
        ihm_port_id: "67",
        note: Some(
            "La Restinga no dispone de estación mareográfica propia: se usa la de La Estaca (El Hierro).",
        ),
    },
];

const EARTH_RADIUS_KM: f64 = 6371.0088;
const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;

/// Distancia ortodrómica (fórmula de Haversine) entre dos puntos, en km.
pub fn haversine_km(from: GeoCoords, to: GeoCoords) -> f64 {
    let lat_from = from.latitude * DEG_TO_RAD;
    let lat_to = to.latitude * DEG_TO_RAD;
    let delta_lat = (to.latitude - from.latitude) * DEG_TO_RAD;
    let delta_lon = (to.longitude - from.longitude) * DEG_TO_RAD;

    let a = (delta_lat / 2.0).sin().powi(2)
        + lat_from.cos() * lat_to.cos() * (delta_lon / 2.0).sin().powi(2);

    2.0 * EARTH_RADIUS_KM * a.sqrt().atan2((1.0 - a).sqrt())
}

/// Resultado de resolver la estación de mareas para una posición.
#[derive(Debug, Clone, PartialEq)]
pub struct StationResolution {
    pub station: &'static TideStation,
    /// Distancia en km, redondeada a dos decimales (igual que la app).
    pub distance_km: f64,
}

/// Busca una estación por su id; `None` si no está en el catálogo.
pub fn find_station_by_id(id: &str) -> Option<&'static TideStation> {
    CANARY_TIDE_STATIONS.iter().find(|station| station.id == id)
}

/// Resuelve de forma determinista la estación mareográfica más cercana.
/// En empates exactos gana la primera del catálogo (orden de declaración).
pub fn resolve_nearest_station(coords: GeoCoords) -> StationResolution {
    let mut best: Option<(&'static TideStation, f64)> = None;

    for station in CANARY_TIDE_STATIONS {
        let distance = haversine_km(
            coords,
            GeoCoords {
                latitude: station.latitude,
                longitude: station.longitude,
            },
        );
        let better = match best {
            None => true,
            Some((_, best_distance)) => distance < best_distance,
        };
        if better {
            best = Some((station, distance));
        }
    }

    let (station, distance) = best.expect("El catálogo de estaciones mareográficas está vacío");

    StationResolution {
        station,
        distance_km: (distance * 100.0).round() / 100.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_entre_puntos_identicos_es_cero() {
        let point = GeoCoords {
            latitude: 28.15,
            longitude: -15.42,
        };
        assert_eq!(haversine_km(point, point), 0.0);
    }

    #[test]
    fn haversine_es_simetrica() {
        let a = GeoCoords {
            latitude: 28.15,
            longitude: -15.42,
        };
        let b = GeoCoords {
            latitude: 28.47,
            longitude: -16.24,
        };
        let forward = haversine_km(a, b);
        let backward = haversine_km(b, a);
        assert!((forward - backward).abs() < 1e-9);
    }

    #[test]
    fn un_grado_de_latitud_es_unos_111_km() {
        // Ground truth geodésico: un grado de latitud ≈ 111.2 km.
        let a = GeoCoords {
            latitude: 28.0,
            longitude: -15.0,
        };
        let b = GeoCoords {
            latitude: 29.0,
            longitude: -15.0,
        };
        let distance = haversine_km(a, b);
        assert!((distance - 111.2).abs() < 0.15);
    }

    #[test]
    fn el_catalogo_tiene_ocho_estaciones() {
        assert_eq!(CANARY_TIDE_STATIONS.len(), 8);
    }

    #[test]
    fn buscar_por_id_encuentra_y_rechaza_desconocidas() {
        assert!(find_station_by_id("arrecife").is_some());
        assert!(find_station_by_id("inexistente").is_none());
    }

    #[test]
    fn la_estacion_mas_cercana_desde_las_palmas_es_las_palmas() {
        let resolution = resolve_nearest_station(GeoCoords {
            latitude: 28.15,
            longitude: -15.42,
        });
        assert_eq!(resolution.station.id, "las-palmas");
    }

    #[test]
    fn la_estacion_mas_cercana_desde_el_sur_de_tenerife_es_santa_cruz() {
        let resolution = resolve_nearest_station(GeoCoords {
            latitude: 28.4,
            longitude: -16.3,
        });
        assert_eq!(resolution.station.id, "santa-cruz-tenerife");
    }

    #[test]
    fn la_distancia_se_redondea_a_dos_decimales() {
        let resolution = resolve_nearest_station(GeoCoords {
            latitude: 28.4,
            longitude: -16.3,
        });
        let scaled = resolution.distance_km * 100.0;
        assert!((scaled - scaled.round()).abs() < 1e-9);
    }
}
