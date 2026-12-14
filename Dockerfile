# ============================================================================
# Imagen de producción del backend PejeDex (multi-stage, usuario no-root).
#
# - El builder compila en release con las migraciones embebidas
#   (`sqlx::migrate!` es una macro de compilación: `migrations/` DEBE estar en
#   el contexto de build).
# - La capa de dependencias se cachea con un `src` stub: mientras no cambien
#   `Cargo.toml`/`Cargo.lock`, las ~293 dependencias no se recompilan.
# - El runtime es debian slim con CA y un usuario sin privilegios. Las fechas
#   usan la tzdb empaquetada en el binario (jiff), no se necesita tzdata.
# - reqwest usa rustls (root certificates embebidos), no depende de OpenSSL.
# ============================================================================

# ---- Etapa 1: builder -------------------------------------------------------
FROM rust:1.100-slim AS builder
WORKDIR /app

# Cache de dependencias: stubs mínimos para compilar solo el grafo de deps.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --lib \
    && rm -rf src target/release/deps/pejedex_backend*

# Código real + migraciones (embebidas en el binario por la macro).
COPY src ./src
COPY migrations ./migrations
RUN cargo build --release --bin pejedex_backend

# ---- Etapa 2: runtime -------------------------------------------------------
# Mismo distrito que el builder (trixie): el binario se linkea contra el glibc
# del builder, así que el runtime debe tenerlo igual o más nuevo.
FROM debian:trixie-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Usuario de sistema sin shell ni hogar writable: el servicio no escribe nada.
RUN useradd --system --uid 10001 --home /var/tmp app

COPY --from=builder /app/target/release/pejedex_backend /usr/local/bin/pejedex_backend

USER app
EXPOSE 3000

# Liveness sin efectos: 200 siempre. La readiness real vive en /health/ready.
ENTRYPOINT ["pejedex_backend"]