-- Ajustes para autenticación:
-- 1. Índice único sobre token_hash: la verificación busca por hash en cada
--    petición (búsqueda O(log n)) y garantiza que no haya dos dispositivos
--    con el mismo token.
-- 2. Se elimina ip_address: no afecta al flujo de autenticación y evita
--    almacenar un dato personal (RGPD).

CREATE UNIQUE INDEX devices_token_hash_key ON devices(token_hash);

ALTER TABLE devices DROP COLUMN ip_address;