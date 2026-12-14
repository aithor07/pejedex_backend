use std::str::FromStr;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// Conexiones simultáneas del pool. Con la caché en proceso y el
/// `last_seen_at` throttled el número de consultas por petición es bajo; 32
/// cubre picos de miles de usuarios sin agotar las conexiones de Postgres
/// (el servidor por defecto admite 100). Si se despliegan varias instancias,
/// usar PgBouncer delante.
const MAX_CONNECTIONS: u32 = 32;

/// Conexiones mantenidas abiertas para evitar la latencia de arranque en frío.
const MIN_CONNECTIONS: u32 = 4;

/// Tiempo máximo esperando una conexión libre del pool. Sin este límite, sqlx
/// espera 30 s por defecto y la petición queda colgada.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn create_pool(database_url: &str) -> Result<PgPool, sqlx::Error> {
    //Los timeouts se envían al servidor como opciones de arranque de la
    //conexión, así afectan a todas las sentencias de esa conexión.
    let options = PgConnectOptions::from_str(database_url)?
        .options([("statement_timeout", "5000ms"), ("lock_timeout", "3000ms")]);

    PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .min_connections(MIN_CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        //Recicla conexiones viejas para no quedarse con sesiones eternas
        //(cambios de contraseña, failover, recarga de configuración).
        .idle_timeout(Some(Duration::from_secs(600)))
        .max_lifetime(Some(Duration::from_secs(1_800)))
        .connect_with(options)
        .await
}
