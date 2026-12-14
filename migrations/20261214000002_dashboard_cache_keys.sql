-- Caché del panel por clave (estación + día + celda geográfica) en lugar de
-- fila singleton:
-- 1. `cache_key` identifica cada entrada y es la clave primaria.
-- 2. `station_id` y `cache_date` permiten auditar/validar y purgar por fecha.
-- 3. Se elimina la restricción singleton (`id = 1`), que hacía que usuarios de
--    estaciones o celdas distintas se invalidaran mutuamente la entrada.
-- La caché es efímera y de solo lectura para el servicio: se descartan las
-- filas antiguas (el formato anterior no tiene `cache_key`).

DELETE FROM dashboard_cache;

ALTER TABLE dashboard_cache DROP CONSTRAINT IF EXISTS dashboard_cache_singleton;
ALTER TABLE dashboard_cache DROP COLUMN IF EXISTS id;

ALTER TABLE dashboard_cache ADD COLUMN cache_key TEXT NOT NULL;
ALTER TABLE dashboard_cache ADD COLUMN station_id TEXT NOT NULL;
ALTER TABLE dashboard_cache ADD COLUMN cache_date DATE NOT NULL;

ALTER TABLE dashboard_cache ADD PRIMARY KEY (cache_key);
CREATE INDEX IF NOT EXISTS dashboard_cache_date_idx ON dashboard_cache (cache_date);
