//! Tareas de mantenimiento periódicas.
//!
//! Se ejecutan en una tarea de fondo (`tokio::spawn`) cada
//! `MAINTENANCE_INTERVAL`, **nunca** dentro de una petición:
//!
//! * Purga de dispositivos huérfanos (>30 días sin actividad), en lotes para
//!   no mantener transacciones largas ni bloquear conexiones del pool.
//! * Purga de filas de caché del panel más antiguas que la retención.
//!
//! La purga de huérfanos usa el predicado `COALESCE(last_seen_at,
//! created_at)`, que tiene un índice de expresión dedicado
//! (`devices_last_activity_idx`), de modo que el barrido es indexado y no un
//! *sequential scan* de toda la tabla.

use std::time::Duration;

use sqlx::PgPool;

use crate::database::cache::{self, CACHE_RETENTION_DAYS};
use crate::state::AppState;

/// Días de inactividad a partir de los cuales un dispositivo se considera
/// huérfano y se purga. Se mide sobre `COALESCE(last_seen_at, created_at)`,
/// así que cubre filas nunca vistas.
pub const ORPHAN_MAX_AGE_DAYS: i32 = 30;

/// Filas borradas por lote. Mantiene cada DELETE corto (y por debajo del
/// `statement_timeout`) aunque haya muchos huérfanos.
pub const PURGE_BATCH_SIZE: i64 = 500;

/// Caducidad de la tarea de mantenimiento.
pub const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Purga los dispositivos huérfanos en lotes de `PURGE_BATCH_SIZE` hasta
/// agotarlos. Devuelve el total de filas borradas. Cada lote es un DELETE
/// independiente, así que la tarea nunca retiene una conexión durante toda
/// la limpieza.
pub async fn purge_orphan_devices(db: &PgPool, max_age_days: i32) -> Result<u64, sqlx::Error> {
    purge_orphan_devices_batched(db, max_age_days, PURGE_BATCH_SIZE).await
}

/// Igual que [`purge_orphan_devices`] con un tamaño de lote explícito (tests
/// y ajustes operativos).
pub async fn purge_orphan_devices_batched(
    db: &PgPool,
    max_age_days: i32,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    let mut total = 0u64;
    loop {
        // El subconsulta con LIMIT usa el índice de expresión y deja que el
        // DELETE sea corto y acotado.
        let result = sqlx::query(
            "DELETE FROM devices WHERE id IN (\
                 SELECT id FROM devices \
                 WHERE COALESCE(last_seen_at, created_at) \
                       < NOW() - make_interval(days => $1) \
                 LIMIT $2\
             )",
        )
        .bind(max_age_days)
        .bind(batch_size)
        .execute(db)
        .await?;

        let deleted = result.rows_affected();
        total += deleted;
        if (deleted as i64) < batch_size {
            break;
        }
    }
    Ok(total)
}

/// Ejecuta una ronda completa de mantenimiento (huérfanos + caché caducada).
/// Los fallos se registran y no detienen la tarea: la siguiente ronda lo
/// reintenta.
pub async fn run_once(state: &AppState) {
    match purge_orphan_devices(&state.db, ORPHAN_MAX_AGE_DAYS).await {
        Ok(0) => {}
        Ok(count) => {
            tracing::info!("Mantenimiento: {count} dispositivo(s) huérfano(s) eliminado(s)")
        }
        Err(error) => tracing::warn!("Mantenimiento: no se pudieron purgar huérfanos: {error}"),
    }

    match cache::purge_old(&state.db, CACHE_RETENTION_DAYS).await {
        Ok(0) => {}
        Ok(count) => {
            tracing::info!("Mantenimiento: {count} fila(s) de caché caducada(s) eliminada(s)")
        }
        Err(error) => tracing::warn!("Mantenimiento: no se pudo purgar la caché: {error}"),
    }
}

/// Bucle de mantenimiento. Primer tick inmediato (limpia al arrancar) y
/// después cada `MAINTENANCE_INTERVAL`. No se solapan ejecuciones: el bucle
/// espera a que termine la ronda anterior.
pub async fn run(state: AppState) {
    let mut ticker = tokio::time::interval(MAINTENANCE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        run_once(&state).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::tokens::{generate_token, hash_token};
    use serial_test::serial;
    use sqlx::types::Uuid;

    async fn test_pool() -> Option<PgPool> {
        let _ = dotenvy::from_filename(".env");
        let url = std::env::var("DATABASE_URL").ok()?;
        crate::database::connection::create_pool(&url).await.ok()
    }

    async fn insert_device(
        pool: &PgPool,
        device_id: Uuid,
        last_seen: Option<jiff::Timestamp>,
        created_at: jiff::Timestamp,
        revoked: bool,
    ) {
        sqlx::query(
            "INSERT INTO devices (id, platform, token_hash, last_seen_at, created_at, revoked) \
             VALUES ($1, 'ios', $2, $3, $4, $5)",
        )
        .bind(device_id)
        .bind(hash_token(generate_token().as_str()).to_vec())
        .bind(last_seen.map(jiff_sqlx::Timestamp::from))
        .bind(jiff_sqlx::Timestamp::from(created_at))
        .bind(revoked)
        .execute(pool)
        .await
        .expect("el dispositivo de prueba debe insertarse");
    }

    async fn device_exists(pool: &PgPool, device_id: Uuid) -> bool {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM devices WHERE id = $1")
            .bind(device_id)
            .fetch_one(pool)
            .await
            .unwrap();
        count > 0
    }

    async fn cleanup(pool: &PgPool, ids: &[Uuid]) {
        for id in ids {
            sqlx::query("DELETE FROM devices WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[serial]
    #[tokio::test]
    async fn purga_los_inactivos_mas_de_30_dias_y_conserva_los_activos() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let now = jiff::Timestamp::now();
        let stale = Uuid::new_v4(); // 31 días sin actividad → se purga
        let recent = Uuid::new_v4(); // ahora mismo → se conserva
        let borderline = Uuid::new_v4(); // 29 días → se conserva

        insert_device(
            &pool,
            stale,
            Some(now - jiff::SignedDuration::from_hours(31 * 24)),
            now - jiff::SignedDuration::from_hours(31 * 24),
            false,
        )
        .await;
        insert_device(&pool, recent, Some(now), now, false).await;
        insert_device(
            &pool,
            borderline,
            Some(now - jiff::SignedDuration::from_hours(29 * 24)),
            now - jiff::SignedDuration::from_hours(29 * 24),
            false,
        )
        .await;

        let purged = purge_orphan_devices(&pool, ORPHAN_MAX_AGE_DAYS)
            .await
            .unwrap();
        assert!(purged >= 1, "debe purgar al menos el dispositivo caducado");
        assert!(
            !device_exists(&pool, stale).await,
            "31 días de inactividad se purga"
        );
        assert!(
            device_exists(&pool, recent).await,
            "un dispositivo activo no se purga"
        );
        assert!(
            device_exists(&pool, borderline).await,
            "29 días de inactividad se conserva"
        );

        cleanup(&pool, &[stale, recent, borderline]).await;
    }

    #[serial]
    #[tokio::test]
    async fn usa_created_at_cuando_last_seen_es_nulo() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let now = jiff::Timestamp::now();
        let never_seen_old = Uuid::new_v4(); // last_seen NULL, creado hace 31 días → se purga
        let never_seen_new = Uuid::new_v4(); // last_seen NULL, creado ahora → se conserva

        insert_device(
            &pool,
            never_seen_old,
            None,
            now - jiff::SignedDuration::from_hours(31 * 24),
            false,
        )
        .await;
        insert_device(&pool, never_seen_new, None, now, false).await;

        purge_orphan_devices(&pool, ORPHAN_MAX_AGE_DAYS)
            .await
            .unwrap();
        assert!(
            !device_exists(&pool, never_seen_old).await,
            "sin actividad se usa created_at"
        );
        assert!(device_exists(&pool, never_seen_new).await);

        cleanup(&pool, &[never_seen_old, never_seen_new]).await;
    }

    #[serial]
    #[tokio::test]
    async fn un_revocado_con_actividad_reciente_se_conserva_bloqueado() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let now = jiff::Timestamp::now();
        let revoked_active = Uuid::new_v4(); // revocado pero activo → NO se purga

        insert_device(&pool, revoked_active, Some(now), now, true).await;

        purge_orphan_devices(&pool, ORPHAN_MAX_AGE_DAYS)
            .await
            .unwrap();
        assert!(
            device_exists(&pool, revoked_active).await,
            "un revocado activo se conserva (no puede re-matricularse)"
        );
        let revoked: bool = sqlx::query_scalar("SELECT revoked FROM devices WHERE id = $1")
            .bind(revoked_active)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(revoked);

        cleanup(&pool, &[revoked_active]).await;
    }

    #[serial]
    #[tokio::test]
    async fn un_revocado_inactivo_se_purga() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let now = jiff::Timestamp::now();
        let revoked_stale = Uuid::new_v4(); // revocado y 31 días inactivo → se purga

        insert_device(
            &pool,
            revoked_stale,
            Some(now - jiff::SignedDuration::from_hours(31 * 24)),
            now - jiff::SignedDuration::from_hours(31 * 24),
            true,
        )
        .await;

        purge_orphan_devices(&pool, ORPHAN_MAX_AGE_DAYS)
            .await
            .unwrap();
        assert!(
            !device_exists(&pool, revoked_stale).await,
            "un revocado inactivo se purga"
        );

        cleanup(&pool, &[revoked_stale]).await;
    }

    #[serial]
    #[tokio::test]
    async fn la_purga_por_lotes_borra_todos_los_huerfanos() {
        let Some(pool) = test_pool().await else {
            eprintln!("sin DATABASE_URL: se omite el test de integración");
            return;
        };
        let now = jiff::Timestamp::now();
        let stale: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
        for id in &stale {
            insert_device(
                &pool,
                *id,
                Some(now - jiff::SignedDuration::from_hours(31 * 24)),
                now - jiff::SignedDuration::from_hours(31 * 24),
                false,
            )
            .await;
        }

        // Lotes de 2: el primero borra 2, el segundo 1 y termina.
        let purged = purge_orphan_devices_batched(&pool, ORPHAN_MAX_AGE_DAYS, 2)
            .await
            .unwrap();
        assert!(
            purged >= 3,
            "debe borrar todos los huérfanos en varios lotes"
        );
        for id in &stale {
            assert!(!device_exists(&pool, *id).await);
        }

        cleanup(&pool, &stale).await;
    }
}
