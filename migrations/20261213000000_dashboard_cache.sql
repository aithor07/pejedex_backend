-- Caché del panel marítimo: una única entrada (fila singleton) con el payload
-- completo de 7 días como JSONB, junto a las coordenadas y el instante de
-- obtención que alimentan las comprobaciones de vigencia (TTL, geovalla y
-- estación), igual que el envelope de `marine_cache` en la app.
CREATE TABLE IF NOT EXISTS dashboard_cache (
    id         smallint PRIMARY KEY DEFAULT 1,
    lat        double precision NOT NULL,
    lon        double precision NOT NULL,
    fetched_at timestamptz NOT NULL,
    payload    jsonb NOT NULL,
    CONSTRAINT dashboard_cache_singleton CHECK (id = 1)
);