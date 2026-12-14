# PejeDex Backend

API REST en Rust (Axum + SQLx + Postgres) que **desacopla la app PejeDex de sus APIs externas**. La app deja de llamar a Open-Meteo, Portus e IHM por su cuenta: ahora hace una única petición `GET /api/dashboard?lat=&lon=&station_id=` y el backend se encarga de todo — consultas externas, cálculos astronómicos, mareas, solunar e índice de actividad — devolviendo exactamente el JSON que la app consume (`MarineDashboardPayload` + `warnings`).

Además, el backend **cachea la respuesta en Postgres**: solo vuelve a llamar a las APIs externas cuando los datos ya no son válidos (más de 60 minutos, cambio de día, desplazamiento > 10 km o cambio de estación), replicando al pie de la letra la política de caché de la app (`marineCacheService.ts`).

---

## Stack

| Tecnología | Uso |
|---|---|
| **Rust** (edition 2024) | Lenguaje |
| **Axum 0.8** | Router HTTP y extracción de parámetros/estado |
| **SQLx 0.9** | Pool de Postgres, migraciones automáticas, JSONB ↔ `serde_json::Value` |
| **Tokio** | Runtime asíncrono |
| **Reqwest** | Cliente HTTP para las APIs externas (timeouts por petición) |
| **Jiff + jiff-sqlx** | Tiempo UTC, zona horaria de Canarias (DST), fechas de previsión y mapeo a `TIMESTAMPTZ`/`DATE` |
| **serde / serde_json** | Serialización con `rename_all = "camelCase"` (contrato TS de la app) |
| **Postgres 18** (Docker) | Persistencia de la caché del panel |
| **tracing / tracing-subscriber** | Avisos observables (fallos de caché, etc.) |

---

## Estructura del proyecto

```
pejedex_backend/
├── Cargo.toml                          # Dependencias (sqlx con feature json)
├── docker-compose.yaml                 # Postgres 18 dev: contenedor `pejedex-db` (loopback)
├── compose.prod.yaml                   # Stack de producción: Postgres + backend + Caddy
├── Dockerfile                          # Imagen multi-stage, usuario no-root
├── .dockerignore                       # Contexto mínimo de build
├── Caddyfile                           # Proxy inverso con HTTPS automático
├── DEPLOY.md                           # Guía de despliegue (Oracle Always Free)
├── .env                                # DB_PASSWORD, SERVER_HOST, SERVER_PORT, DATABASE_URL, ADMIN_TOKEN, TRUST_PROXY
├── migrations/
│   ├── 20261213000000_dashboard_cache.sql   # Tabla de caché del panel
│   ├── 20261214000000_devices.sql           # Tabla de dispositivos (auth por dispositivo)
│   ├── 20261214000001_devices_auth.sql      # Índice único de token_hash (sin IP: RGPD)
│   ├── 20261214000002_dashboard_cache_keys.sql  # Caché por (estación, día, celda)
│   └── 20261214000003_devices_indexes.sql   # Índice de purga + NOT NULL
└── src/
    ├── main.rs                         # Arranque: config → pool → migraciones → router → graceful shutdown
    ├── lib.rs                          # (placeholder de cargo init)
    ├── state.rs                        # AppState: pool, cliente HTTP, caché L1, limitadores, readiness
    ├── maintenance.rs                  # Purga programada de huérfanos (por lotes) y caché
    ├── config/
    │   └── config.rs                   # Config desde variables de entorno + validate()
    ├── database/
    │   ├── mod.rs                      # pub mod cache; pub mod connection;
    │   ├── connection.rs               # create_pool: 32 conexiones, timeouts de adquisición y sentencia
    │   └── cache.rs                    # Caché L1/L2 con single-flight, TTL, geovalla y estación
    ├── stations.rs                     # Catálogo de 8 estaciones + haversine + resolución
    ├── auth/
    │   ├── mod.rs                      # pub mod admin; pub mod middleware; pub mod tokens;
    │   ├── tokens.rs                   # generate_token (32 bytes CSPRNG → 64 hex) + hash_token (SHA-256)
    │   ├── middleware.rs               # bearer_token + require_auth (Bearer → hash → BD → DeviceId)
    │   └── admin.rs                    # require_admin (comparación en tiempo constante) + revoke_device
    └── api/
        ├── mod.rs                      # astronomy, dashboard, error, health, marine,
        │                               # rate_limit, register, solunar, time, tides, weather
        ├── dashboard.rs                # Handler del endpoint consolidado + DTOs
        ├── error.rs                    # Errores uniformes { "error": "..." } (400/401/404/429/500/502)
        ├── health.rs                   # GET /health (liveness) + /health/ready (cacheado, 503 si falla)
        ├── register.rs                 # POST /api/register (upsert + rotación de token + no-store)
        ├── rate_limit.rs               # Registro 1/min por IP; panel 30/min por dispositivo
        ├── weather.rs                  # Open-Meteo Forecast (meteorología)
        ├── marine.rs                   # Open-Meteo Marine (oleaje)
        ├── tides.rs                    # Portus (extremos) + IHM (mensual) + dedup
        ├── time.rs                     # Hora de Canarias (DST), fechas, nombres en español
        ├── astronomy.rs                # Efemérides Meeus (sol/luna), fase lunar
        └── solunar.rs                  # Períodos solunar (Knight) + índice de actividad
```

**Convención de capas**: cada módulo de `api/` contiene el handler **y** la llamada externa/cálculo correspondiente (no hay capa `services/` separada). `dashboard.rs` orquesta: valida, resuelve estación, consulta caché, y si es *miss* lanza las tres consultas externas en paralelo y fusiona todo por fecha.

---

## Endpoints

### `GET /health`

**Liveness**: responde `200` de inmediato sin tocar la base de datos ni las APIs externas. Es lo que deben consultar los balanceadores.

### `GET /health/ready`

**Readiness**: comprueba en paralelo (latencia total = máximo, no suma) cinco dependencias con sus timeouts:

| Check | Objetivo | Timeout |
|---|---|---|
| `db_service` | `SELECT 1` contra Postgres | 3 s |
| `open_meteo_forecast` | `api.open-meteo.com/v1/forecast` | 5 s |
| `open_meteo_marine` | `marine-api.open-meteo.com/v1/marine` | 5 s |
| `portus` | `portus.puertos.es/portussvr/api` | 5 s |
| `ihm_tide` | `ideihm.covam.es/api-ihm/getmarea` | 5 s |

Cada servicio responde `ServiceStatus { service, status: "up" | "down" | "timeout", message, latency_ms, http_code }`. El resultado se **cachea 45 s** y se refresca en *single-flight* (varias sondas simultáneas no multiplican las consultas), y devuelve `503` si alguna dependencia crítica está caída. Los mensajes al cliente son genéricos; el detalle queda en los logs.

### `GET /api/dashboard`

Endpoint único y consolidado. Parámetros de consulta:

| Parámetro | Obligatorio | Validación |
|---|---|---|
| `lat` | sí | -90..90 (grados decimales WGS84; `NaN`/inf rechazados) |
| `lon` | sí | -180..180 |
| `station_id` | no | id del catálogo; desconocido → `400` |
| `source` | no | `'gps' \| 'manual' \| 'default'`; ausente = `'gps'` |
| `label` | no | etiqueta legible (≤120 caracteres, sin caracteres de control); ausente = nombre de la estación |

Errores:
- `400` — parámetros inválidos (rangos, `source`, estación desconocida).
- `502` — meteorología u oleaje fallan (fuentes **críticas**), o fallo de serialización.
- Las mareas **nunca bloquean**: sus problemas van al array `warnings`.

#### Respuesta (camelCase, contrato TS de la app)

```jsonc
{
  "locationLabel": "Las Palmas",
  "positionSource": "gps",              // gps | manual | default
  "coords": { "latitude": 28.1236, "longitude": -15.4363 },
  "stationId": "las-palmas",
  "stationName": "Las Palmas de Gran Canaria",
  "stationDistanceKm": 2.41,
  "lastSyncedAt": "2026-12-13T20:04:22.926264083Z",  // ISO UTC con Z
  "days": [ /* 7 días, ver abajo */ ],
  "warnings": []                        // posición de respaldo primero, luego mareas
}
```

Cada día (`DailyForecast`):

```jsonc
{
  "date": "2026-12-13",
  "dayName": "domingo", "dayShort": "dom",
  "weather": {
    "tempMaxC": 21.4, "tempMinC": 18.9, "weatherCode": 2,
    "conditionLabel": "Parcialmente nublado", "icon": "cloud",  // glifo MaterialCommunityIcons
    "pressureMeanHpa": 1018.2, "pressureMaxHpa": 1020.1, "pressureMinHpa": 1016.0
  },
  "wind": {
    "speedKn": 12.5, "speedKmh": 23.1,          // nudos + conversión a 1 decimal
    "directionDeg": 45.0, "directionLabel": "NE" // rosa de 16 rumbos
  },
  "swell": {
    "waveHeightMaxM": 1.2, "wavePeriodMaxS": 7.0,
    "waveDirectionDeg": 300.0, "waveDirectionLabel": "NW"  // None si mar en calma
  },
  "tides": [
    { "kind": "pleamar", "time": "04:12", "localIso": "2026-12-13T04:12",
      "heightM": 1.234, "source": "portus" }      // pleamar | bajamar; portus | ihm
  ],
  "solar":  { "sunrise": "07:12", "sunset": "18:24" },
  "lunar":  {
    "moonrise": "10:03", "moonset": "21:45",
    "upperTransit": "15:50", "lowerTransit": "03:35",
    "phaseName": "Cuarto creciente", "illuminationPct": 52,
    "phaseAngleDeg": 94.3, "waxing": true
  },
  "solunar": [
    { "kind": "major", "anchor": "transeo-superior",
      "start": "09:50", "end": "11:50", "center": "10:50" }
  ],
  "activityIndex": 68                          // 0–100
}
```

Notas del contrato:
- `warnings` va **fuera** del payload (la app lo separa: el servicio devuelve `{ payload, warnings, fromCache }`). Orden: primero el aviso de posición de respaldo (`source=default` → `"Ubicación no disponible: se muestran datos de Las Palmas de Gran Canaria."`), después los avisos de mareas.
- `positionWarning` es `null`/ausente para `gps` y `manual`.
- Estación elegida a mano (`station_id`) gobierna **solo las mareas**; el resto sigue siendo de la posición.
- **Protegido**: requiere `Authorization: Bearer <token>` de dispositivo (ver [Autenticación por dispositivo](#autenticación-por-dispositivo)). Sin token válido → `401` uniforme.

### `POST /api/register`

Matriculación de un dispositivo. La app envía su UUID estable y la plataforma:

```jsonc
// Petición (camelCase)
{ "deviceId": "550e8400-e29b-41d4-a716-446655440000", "platform": "ios" }
```

- `platform`: lista cerrada `ios | android | otro` (cualquier otro valor → `400`).
- `deviceId`: UUID v4 válido (se recorta espacios; inválido → `400`).
- Respuesta `200`: `{ "token": "<64 hex>" }`. **El token solo se entrega en este momento**: en la BD solo se guarda su hash SHA-256.
- **Rate limit estricto**: 1 petición por minuto por clave (IP de origen), sin ráfaga; la ventana empieza en la última petición *aceptada*. Excedido → `429` con cabecera `Retry-After`.
- Tras un registro exitoso se lanza (best-effort) la **purga de huérfanos**: dispositivos sin actividad desde hace más de 30 días se eliminan.
- Re-registro (mismo `deviceId`): rota el token, conserva `created_at` y **nunca revive** un dispositivo revocado (`revoked` se mantiene `TRUE`).
- Pública (no requiere token): es la puerta de entrada de la app.

### `POST /admin/revoke/{device_id}`

Revocación administrativa de un dispositivo (lo bloquea de forma permanente):

- Requiere `Authorization: Bearer <ADMIN_TOKEN>` (variable de entorno del servidor, **no** un token de dispositivo). Comparación en tiempo constante.
- `200` → `{ "status": "revoked" }` (idempotente: revocar dos veces devuelve 200 ambas).
- `404` → dispositivo inexistente (`{ "error": "Dispositivo no encontrado" }`).
- `401` → token ausente/incorrecto (uniforme).
- Si `ADMIN_TOKEN` no está definido en el entorno, **la ruta no se monta** (cualquier llamada → `404`): nunca queda un endpoint de administración abierto por descuido.
- Tras revocar, el middleware rechaza al dispositivo con `401` en `/api/dashboard` y el re-registro no lo revive.

---

## Flujo del handler `/api/dashboard`

1. **Validar** parámetros (`lat`, `lon`, `source`; estación desconocida → 400).
2. **Resolver estación**: elegida a mano o la más cercana por haversine (empates gana la primera del catálogo).
3. **Consultar caché** (`cache::load`, best-effort: fallo de DB → aviso `tracing::warn` + treated as *miss*).
4. **Hit** (`is_cache_valid`): devolver el payload cacheado **tal cual** (`lastSyncedAt` se conserva en el instante de obtención), pero sustituir `warnings` por avisos frescos (solo el consejo de posición). Reflejo exacto de `dashboardService.ts`.
5. **Miss**: lanzar en paralelo (`tokio::join!`) las tres consultas externas, fusionar por fecha, calcular efemérides/solunar localmente, construir `DashboardResponse`, serializar a `serde_json::Value`, **guardar en caché** y devolver. La caché guarda exactamente lo que se devuelve.
6. Escritura best-effort: fallo → `tracing::warn` + la respuesta se sirve igualmente.

### Crítico vs. no crítico

| Fuente | Criticidad | Fallo |
|---|---|---|
| Open-Meteo Forecast (meteorología) | crítica | 502 |
| Open-Meteo Marine (oleaje) | crítica | 502 |
| Portus + IHM (mareas) | no crítica | `warnings`, panel sigue funcionando |

---

## Caché del panel (L1 en proceso + L2 en Postgres)

- **L1 (`DashboardCache`)**: `HashMap` en proceso con una entrada por `(estación, día, celda geográfica de 0,05°)`, acotado a 512 entradas (desaloja las más antiguas). Es el camino caliente: un *hit* no toca Postgres ni las APIs externas.
- **L2 (tabla `dashboard_cache`)**: clave primaria `cache_key`, más `station_id`, `cache_date`, `lat`, `lon`, `fetched_at` y `payload` (JSONB con `stationId`, `lastSyncedAt`, `days` y los avisos de mareas). Sobrevive a reinicios. La tarea de mantenimiento purga las filas de más de 7 días.
- **Single-flight**: ante un *miss*, solo un solicitante por clave consulta las fuentes; el resto espera y reutiliza el resultado. Evita el *thundering herd* al expirar el TTL o cambiar el día.
- **Validez** (`is_cache_valid`, función pura):
  1. **TTL**: antigüedad entre 0 y 60 minutos (`CACHE_TTL_MS = 60 * 60_000`). Un reloj que fue hacia atrás invalida la entrada.
  2. **Día calendario**: `payload.days[0].date === today_canary_iso()` (cambio de día → miss).
  3. **Geovalla**: desplazamiento haversine ≤ 10 km (`CACHE_GEOFENCE_KM = 10.0`).
  4. **Estación**: `payload.stationId ===` estación esperada (elegida o la más cercana).
- **Sin fuga entre usuarios**: de la caché solo se sirven datos de la estación; `locationLabel`, `coords`, `positionSource` y `stationDistanceKm` se reconstruyen con la petición actual en cada respuesta.
- **Best-effort**: ningún fallo de DB rompe la carga del panel.

Evidencia en vivo: miss ≈ 600 ms (APIs externas) vs. hit ≈ 2 ms; `lastSyncedAt` idéntico en el hit; la caché sobrevive al reinicio del servidor (la DB es la fuente de verdad).

---

## Catálogo de estaciones (8, Canarias)

Definido en `src/stations.rs` (`CANARY_TIDE_STATIONS`). El orden importa: en empates de distancia gana la primera.

| id | Nombre | Isla | Portus id | IHM id |
|---|---|---|---|---|
| `las-palmas` | Las Palmas de Gran Canaria | Gran Canaria | 14210 | 56 |
| `santa-cruz-tenerife` | Santa Cruz de Tenerife | Tenerife | 14150 | 60 |
| `los-cristianos` | Los Cristianos | Tenerife | 14140 | 63 |
| `arrecife` | Arrecife | Lanzarote | 14230 | 53 |
| `puerto-del-rosario` | Puerto del Rosario | Fuerteventura | 14220 | 54 |
| `santa-cruz-la-palma` | Santa Cruz de La Palma | La Palma | 14110 | 66 |
| `san-sebastian-gomera` | San Sebastián de La Gomera | La Gomera | 14130 | 65 |
| `la-restinga` | La Restinga | El Hierro | 14120 | 67 |

`haversine_km` con `EARTH_RADIUS_KM = 6371.0088`. La distancia de la respuesta se redondea a 2 decimales.

---

## Fuentes externas y cálculos

### Meteorología — `api/weather.rs`
- `https://api.open-meteo.com/v1/forecast`, timezone `Atlantic/Canary`, 7 días (`FORECAST_DAYS`), timeout 12 s.
- Campos diarios: `temperature_2m_max/min`, `weather_code`, `wind_speed_10m_max`, `wind_direction_10m_dominant`, `surface_pressure_mean/max/min`.
- Validación estricta (replica el `requireNumber` de la app): cualquier campo nulo/ausente es error.
- Etiquetas de condición WMO en español + glifo MaterialCommunityIcons; rosa de 16 rumbos; nudos → km/h a 1 decimal.

### Oleaje — `api/marine.rs`
- `https://marine-api.open-meteo.com/v1/marine`, 7 días, timeout 12 s.
- Campos: `wave_height_max`, `wave_period_max`, `wave_direction_dominant` (opcional: mar en calma → `None`).

### Mareas — `api/tides.rs`
- **Portus** (`https://portus.puertos.es/portussvr/api`): extremos (`SEA_LEVEL_PLEABAJA`, `locale=es`) + serie horaria (`SEA_LEVEL`). Timeout 10 s.
- **IHM** (`https://ideihm.covam.es/api-ihm/getmarea`): meses en lotes paralelos con `tokio::task::JoinSet` (`request=gettide&id={ihmPortId}&format=json&month=YYYYMM`). Timeout 10 s.
- **Dedup**: mismo tipo (`pleamar`/`bajamar`) dentro de una ventana de 90 minutos (`DUPLICATE_WINDOW_MS = 90 * 60_000`) cuenta como duplicado.
- `heightM` redondeado a 3 decimales con redondeo fiel a JS (`Math.round`).
- `fetch_tide_forecast` es **infalible**: devuelve `TideForecastResult { events_by_date, warnings }`. Los problemas se comunican como avisos.
- Ventana de fechas: `forecast_date_window(today_canary_iso(), FORECAST_DAYS)` — arranca en el día local de Canarias de hoy.

### Tiempo de Canarias — `api/time.rs`
- Zona `Atlantic/Canary` resuelta con la tzdb de jiff **empaquetada en el binario** (`tzdb-bundle-always`): no depende del `zoneinfo` del sistema. `today_canary_iso`, `local_midnight_utc`, `local_day_bounds`, `day_name_es` (nombres completos y cortos en español).

### Astronomía — `api/astronomy.rs`
- Port de las efemérides de Meeus: coordenadas de Sol y Luna, cruces por el horizonte (orto/ocaso) y tránsitos (superior/inferior), fase lunar (nombre, iluminación %, ángulo, creciente/extrema). Tests golden contra valores de referencia.
- `js_round(value) = (value + 0.5).floor()` — redondeo idéntico al JS.

### Solunar — `api/solunar.rs`
- Teoría de Knight. Anclas: transeo-superior y nadir (**mayores**, ±60 min), orto-lunar y ocaso-lunar (**menores**, ±30 min). Períodos ordenados por `HH:MM`.
- Índice de actividad: `PHASE_WEIGHT = 0.6` (posición angular de la Luna) + `WEATHER_WEIGHT = 0.4`, normalizado 0–100. Tests golden.

---

## Base de datos

- **Docker**: `docker-compose.yaml` levanta `postgres:18` como contenedor `pejedex-db` (usuario `pejedex`, db `pejedex`, puerto 5432 publicado solo en `127.0.0.1`, volumen `pejedex_data`).
- **Pool**: `create_pool` con `max_connections(32)`, `min_connections(4)`, `acquire_timeout(3 s)` y `statement_timeout`/`lock_timeout` por conexión (5 s / 3 s); el pool se comparte en `AppState` entre todas las peticiones (no se abren conexiones por petición).
- **Esquema**: `dashboard_cache` (caché del panel), `devices` (dispositivos y tokens hasheados) + `_sqlx_migrations`. La migración se aplica automáticamente al arrancar; no hay comandos manuales de schema.

---

## Configuración (`.env`)

```ini
SERVER_HOST=127.0.0.1
SERVER_PORT=3000
DATABASE_URL=postgres://pejedex:<PASSWORD>@localhost:5432/pejedex
DB_PASSWORD=<password del contenedor>
ADMIN_TOKEN=<openssl rand -hex 32>   # opcional; sin él /admin/* no se monta
TRUST_PROXY=false                    # true solo detrás de un proxy propio que añade X-Forwarded-For
```

`Config::from_env()` carga el `.env` con `dotenvy`, exige `SERVER_HOST`, `SERVER_PORT` y `DATABASE_URL`, valida que el puerto no sea 0 y avisa si `ADMIN_TOKEN` es corto. El archivo `.env` debe tener permisos `600` para que no lo lea otro usuario local.

**`TRUST_PROXY`**: por defecto `false` (se ignora `X-Forwarded-For` y se usa la IP de la conexión). Con `true` se toma la entrada derecha de `X-Forwarded-For` y las peticiones sin una IP válida en esa cabecera reciben `403`; actívalo únicamente si el puerto 3000 no es alcanzable directamente y el proxy de delante sobrescribe/añade la cabecera.


---

## Ejecución

```bash
# 1. Levantar la base de datos
docker compose up -d

# 2. (opcional) Verificar que Postgres responde
docker exec pejedex-db pg_isready -U pejedex

# 3. Ejecutar el backend (aplica migraciones automáticamente)
cargo run

# 4. Probar
curl http://127.0.0.1:3000/health
curl "http://127.0.0.1:3000/api/dashboard?lat=28.1236&lon=-15.4363&source=gps&label=Las%20Palmas"
```

### Tests

```bash
cargo test        # 150 tests (unitarios + integración con DB real; los de DB se omiten sin DATABASE_URL)
cargo clippy --all-targets
cargo audit
cargo deny check advisories bans licenses sources
```

> `cargo audit`/`cargo deny` requieren instalar las herramientas (`cargo install cargo-audit cargo-deny --locked`). Las fechas se gestionan con `jiff` + `jiff-sqlx`; `chrono` ya no forma parte del árbol de dependencias y no hay avisos ignorados en `deny.toml`.

Cobertura de tests: estaciones (8, haversine, resolución), meteorología (9), oleaje (6), tiempos canarios/DST, mareas (8), astronomía (golden), solunar (golden), dashboard (fusión, avisos, posición, etiqueta >120, caché L1 acotada), caché (TTL límite exacto, reloj hacia atrás, cambio de día, geovalla 10 km, estación, payload corrupto, entrada fresca, clave por celda, conservación de avisos de mareas), errores uniformes, tokens (generación/hash), rate limit (ventana sin ráfaga, purga, clave por XFF/conexión, fail-closed con proxy), registro (hash, rotación, re-registro revocado, validación 400, cuerpo >16 KB → 413, `no-store`), readiness (caché 45 s, 503 si falla), purga de huérfanos (30 días, `created_at` fallback, revocados activos/inactivos, borrado por lotes) y middleware/auth (401 uniforme, `last_seen_at` con throttle, revocado → 401, comparación en tiempo constante, revocación idempotente/404, token de dispositivo ≠ token de admin).

Los tests de integración con DB real están anotados con `#[serial]` (`serial_test`): la purga de huérfanos es global y dos tests en paralelo podían borrar las filas del otro (flake real observado y corregido).

---

## Decisiones de diseño

1. **Endpoint único consolidado** sobre rutas granulares: la app hace una sola llamada y recibe todo el panel.
2. **CamelCase en toda la respuesta** vía `#[serde(rename_all = "camelCase")]`: la app no necesita cambiar sus tipos TS.
3. **La posición la aporta siempre la app** (parámetros explícitos); el servidor nunca la infiere.
4. **Validación global de rangos** (no restringir a Canarias): cualquier `lat/lon` válido se acepta.
5. **`fetch_tide_forecast` infalible**: refleja la semantics de la app (las mareas nunca rompen el panel).
6. **Caché por `(estación, día, celda de 0,05°)`** en L1 (memoria acotada) + L2 (Postgres con clave `cache_key`): soporta miles de usuarios con coordenadas distintas sin compartir datos entre ellos y sin crecer sin límite.
7. **Hit reconstruye los campos de la petición**: `locationLabel`, `coords`, `positionSource`, `stationName`, `stationDistanceKm` y los avisos de posición salen siempre de la petición actual; `lastSyncedAt` se conserva del momento de la obtención.
8. **La caché solo guarda datos de la estación**: nunca la etiqueta ni las coordenadas exactas del usuario; así un hit con otra etiqueta u otra posición dentro de la celda no filtra información ajena.
9. **Caché best-effort**: un fallo de la DB no rompe la petición; el *miss* se resuelve igualmente contra las fuentes externas.
10. **Liveness y readiness separados**: `/health` no hace I/O (balanceadores); `/health/ready` sondea dependencias con caché de 45 s, *single-flight* y `503` si alguna falla.
11. **Defensa en profundidad HTTP**: timeout global de 8 s, presupuesto de 3 s para mareas, compresión gzip, cuerpo de `/api/register` limitado a 16 KB y apagado ordenado ante SIGINT/SIGTERM.
12. **Escrituras de `last_seen_at` amortiguadas** (como mucho cada 5 min): evita una escritura por petición autenticada.
13. **Módulos de `api/` autocontenidos** (handler + llamada externa + cálculos): sin capa `services/` separada.
14. **Catálogo de estaciones local** (const Rust): no hay migración de species ni de estaciones; son constantes compiladas.
15. **Auth por dispositivo con token de un solo uso de entrega**: el token de 256 bits se genera en el servidor, se entrega una única vez en el registro y en la BD solo vive su hash SHA-256 (índice único para la búsqueda O(log n) del middleware). La respuesta de registro lleva `Cache-Control: no-store`.
16. **Identidad = UUID que aporta la app**: el servidor no deriva identidad por IP ni por ningún dato personal (RGPD: ni se guarda la IP).
17. **Errores uniformes y genéricos**: 401 idéntico para todas las causas de rechazo de auth; los 500/502 no exponen detalles internos (correlación por UUID en logs).
18. **Rate limit sin ráfaga y fail-closed detrás de proxy**: 1/min por IP en `/api/register`, 30/min por dispositivo en `/api/dashboard`; `TRUST_PROXY` controla si se acepta `X-Forwarded-For`.
19. **Purga de huérfanos programada, no en la petición**: tarea de mantenimiento al arrancar y cada 6 h, por lotes de 500 con índice de expresión; solo por inactividad (30 días), nunca por `revoked`.
20. **Admin con token de entorno y comparación en tiempo constante**; sin `ADMIN_TOKEN` la ruta no se monta (404), nunca queda admin abierto por descuido.
21. **Auditoría de dependencias en CI/local**: `cargo audit` y `cargo deny check advisories bans licenses sources` (política en `deny.toml`); `clippy --all-targets` limpio.

---

## Autenticación por dispositivo

Objetivo: que **solo la app PejeDex** pueda usar el backend. La identidad es un UUID por instalación; el servidor emite un token de 256 bits y **solo guarda su hash**.

### Flujo de matriculación

1. La app genera (o recupera) un **UUID v4 estable por instalación** y llama a `POST /api/register` con `{ deviceId, platform }`.
2. El servidor genera un token de **256 bits con CSPRNG** (`rand::thread_rng`) → 64 caracteres hex, calcula su **SHA-256** y guarda solo el hash (`token_hash`, índice único) en la tabla `devices`.
3. El token en claro se entrega **una única vez** en la respuesta; la app lo guarda en **SecureStore** (iOS) / Keystore (Android).
4. Cada petición a `/api/dashboard` lleva `Authorization: Bearer <token>`.

Tabla `devices` (migraciones `20261214000000_devices.sql` + `20261214000001_devices_auth.sql`):

| Columna | Tipo | Notas |
|---|---|---|
| `id` | `uuid` PK | UUID que aporta la app |
| `platform` | `varchar(20)` | `ios \| android \| otro` (lista cerrada; otros valores → 400) |
| `token_hash` | `bytea` UNIQUE | SHA-256 del token; **el token nunca se guarda** |
| `revoked` | `bool` | `TRUE` = dispositivo bloqueado |
| `created_at` | `timestamptz` | no cambia en re-registros |
| `last_seen_at` | `timestamptz` | lo actualiza el middleware en cada petición válida |

**RGPD**: no se guarda ninguna IP ni dato personal. La migración de auth elimina la columna `ip_address` que el esquema inicial tenía; la IP solo se usa en memoria (como clave del rate limit) y nunca se persiste.

### Middleware (`auth/middleware.rs`)

`require_auth` (Axum `from_fn_with_state` + `route_layer` sobre el sub-router de `/api/dashboard`):

1. Extrae `Authorization: Bearer <token>` (`bearer_token`).
2. SHA-256 del token → búsqueda por `token_hash` con `revoked = FALSE`.
3. Actualiza `last_seen_at = NOW()` como mucho una vez cada 5 minutos (throttle; la purga mide inactividad en días).
4. Inyecta `DeviceId(Uuid)` en las request extensions (el handler del dashboard no cambia: la auth es transparente para la lógica de caché y fusión).

Rechazos **uniformes** `401 { "error": "No autorizado" }` para: cabecera ausente, esquema distinto, token mal formado, token inexistente y dispositivo revocado. **Fallo de BD → 500** (distinto del 401, para que la app distinga "token inválido" de "servicio caído").

`/health` y `/api/register` son públicos; `/api/dashboard` está protegido.

### Rate limiting (`api/rate_limit.rs`)

**Registro (`POST /api/register`)**

- **1 petición por minuto por IP**, **sin ráfaga**: la ventana de 60 s (`REGISTER_WINDOW`) empieza en la última petición *aceptada* (el cooldown se alarga con cada éxito; las peticiones rechazadas no alargan la ventana).
- La IP se obtiene de la **conexión** (`ConnectInfo`) y se canonicaliza a `IpAddr`. `X-Forwarded-For` **solo** se usa si `TRUST_PROXY=true`, en cuyo caso se toma la entrada derecha (la que añade el proxy) y, si no hay cabecera válida, se responde `403` (fallo cerrado). Sin `TRUST_PROXY`, falsificar la cabecera no crea una cubeta nueva.
- Middleware `route_layer`; las entradas caducadas se purgan como mucho una vez por ventana. El mutex tolera el envenenamiento (`unwrap_or_else(into_inner)`): un pánico no bloquea la ruta para siempre.
- Excedido → `429` + cabecera `Retry-After` (segundos enteros redondeados hacia arriba).

**Panel (`GET /api/dashboard`)**

- **30 peticiones por minuto y por dispositivo** (`DASHBOARD_MAX_REQUESTS`), para que un token no pueda agotar la cuota de las APIs externas.
- El límite se aplica **después** de `require_auth` (necesita el `DeviceId`) y devuelve `429` + `Retry-After`.

### Purga de huérfanos (dispositivos inactivos)

- `purge_orphan_devices` borra dispositivos con `COALESCE(last_seen_at, created_at)` anterior a **30 días** (`ORPHAN_MAX_AGE_DAYS = 30`); el `COALESCE` cubre filas que nunca han sido vistas.
- Se ejecuta en la **tarea de mantenimiento** (`maintenance.rs`): al arrancar y cada 6 horas, **nunca dentro de una petición**. Borra por lotes de 500 filas y usa el índice de expresión `devices_last_activity_idx`, así que no hace *sequential scan* ni transacciones largas.
- **Solo purga por inactividad, NO por `revoked`**: un revocado que sigue registrándose renueva su `last_seen_at` y conserva su fila → sigue revocado/bloqueado para siempre (no puede re-matricularse). Un revocado inactivo más de 30 días sí se purga.

### Revocación administrativa (`auth/admin.rs`)

- `POST /admin/revoke/{device_id}` con `Authorization: Bearer <ADMIN_TOKEN>` (ver [Endpoints](#post-adminrevokedevice_id)).
- `ADMIN_TOKEN` es variable de entorno del servidor (generado con `openssl rand -hex 32`, en `.env`, que está en `.gitignore`). La comparación es **en tiempo constante** (OR de XOR sobre todos los bytes: el tiempo no revela en qué posición difieren).
- Si `ADMIN_TOKEN` no está definido (o viene vacío), la ruta **no se monta** → cualquier llamada `404`: nunca queda un endpoint de administración abierto por descuido.
- Un token de dispositivo **no** sirve como token de admin (401).

### Comportamiento en reinstalaciones

La identidad es el `deviceId` que aporta la app, así que el resultado depende de si la app conserva el UUID al reinstalar:

| Escenario | Resultado |
|---|---|
| Reinstala **conservando el mismo `deviceId`** | El upsert toca la misma fila: el token rota pero `revoked` sigue `TRUE` → el dispositivo queda **bloqueado para siempre** (intención: un dispositivo revocado no vuelve solo). |
| Reinstala con un **`deviceId` nuevo** | Fila nueva con `revoked = FALSE` → funciona. La fila revocado vieja sobrevive hasta acumular >30 días de inactividad (entonces se purga). |

Es una limitación inherente de la identidad por device-ID. **Mitigación (implementada en la app)**: el UUID se persiste en SecureStore (Keychain en iOS, que sobrevive a la reinstalación), de modo que reinstalar conserva el mismo `deviceId`. Ver decisión C4 (riesgo de rotación anónima aceptado) en el historial de commits.

### TLS y contenedización en producción

El backend habla HTTP interno; el TLS termina en un **reverse proxy** (Caddy con
certificados automáticos de Let's Encrypt) que es la única superficie pública
(80/443). La imagen es multi-stage con usuario **no-root**, y el stack de
producción (`compose.prod.yaml`) no publica el 3000 ni el 5432.

Guía completa paso a paso en **`DEPLOY.md`** (Oracle Cloud Always Free, DNS,
`.env` de producción, build de la app en macOS con `EXPO_PUBLIC_BACKEND_URL`).