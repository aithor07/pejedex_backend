-- Índice de expresión para la purga de dispositivos huérfanos: la consulta
-- filtra por `COALESCE(last_seen_at, created_at)`, que sin este índice
-- obligaba a un sequential scan de toda la tabla.

CREATE INDEX IF NOT EXISTS devices_last_activity_idx
    ON devices (COALESCE(last_seen_at, created_at));

-- Endurecimiento del esquema: token_hash y platform no deben ser nulos.
-- Las filas sin token_hash no son autenticables (se crearon antes de exigir
-- token); se eliminan para poder aplicar NOT NULL. Las plataformas nulas se
-- normalizan a 'otro' (valor de la lista cerrada).

DELETE FROM devices WHERE token_hash IS NULL;
UPDATE devices SET platform = 'otro' WHERE platform IS NULL;

ALTER TABLE devices ALTER COLUMN token_hash SET NOT NULL;
ALTER TABLE devices ALTER COLUMN platform SET NOT NULL;
