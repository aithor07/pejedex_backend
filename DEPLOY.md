# Despliegue en Oracle Cloud Always Free

Stack: **Caddy (HTTPS) → backend Rust → Postgres**. Solo Caddy escucha
80/443; el backend y la base de datos viven en la red interna de compose.

## 1. La instancia

- **Always Free** recomendado: 1× **Ampere A1 (ARM, 4 OCPU / 24 GB)** o
  2× **AMD micro** (x86). La imagen Docker es multi-arquitectura, ambas valen.
- Sistema: **Ubuntu 22.04/24.04** o **Oracle Linux 8/9**.
- **IP pública** permanente (reservada).
- **Regla de ingress** en la Security List (consola OCI → VCN → Security List):
  TCP **80** y **443** desde 0.0.0.0/0. SSH 22 ya existe.
- **NO abras el 3000 ni el 5432**: el backend solo se alcanza desde Caddy.

## 2. DNS

Un registro **A** `pedex.tudominio.com` → IP pública. Sin dominio, Caddy usa
certificados autofirmados (la app iOS necesitaría instalar la CA; con dominio
los certificados Let's Encrypt los reconoce iOS sin pasos extra).

## 3. Preparar el servidor

```bash
ssh ubuntu@IP_PUBLICA

# Docker + plugin compose
curl -fsSL https://get.docker.com | sudo sh
sudo usermod -aG docker $USER
newgrp docker   # o reabrir la sesión

# Firewall del SO (Ubuntu: ufw inactivo por defecto; Oracle Linux: firewalld)
sudo ufw allow 80,443/tcp    # solo si ufw está activo
# Oracle Linux:
# sudo firewall-cmd --permanent --add-port=80/tcp --add-port=443/tcp && sudo firewall-cmd --reload
```

## 4. Clonar y configurar

El repo es privado: usa tu clave SSH (`~/.ssh/id_ed25519`) o un deploy token.

```bash
git clone https://github.com/aithor07/pejedex_backend.git
cd pejedex_backend

# .env de producción (permisos 600)
cat > .env <<EOF
DB_PASSWORD=$(openssl rand -hex 24)
ADMIN_TOKEN=$(openssl rand -hex 32)
SITE_ADDRESS=pedex.tudominio.com
EOF
chmod 600 .env
```

- `DB_PASSWORD`: protégelo; es la contraseña de Postgres.
- `ADMIN_TOKEN`: opcional. Sin él `/admin/*` no se monta (404). Con él,
  revoca dispositivos con `POST /admin/devices/{uuid}/revoke` +
  `Authorization: Bearer <ADMIN_TOKEN>`.
- `SITE_ADDRESS`: el dominio del registro A (default `localhost` = autofirmado).

## 5. Arrancar

```bash
docker compose -f compose.prod.yaml up -d --build
docker compose -f compose.prod.yaml ps
```

La primera vez compila el backend dentro de la imagen (varios minutos; en ARM
tarda algo más). Verifica:

```bash
curl https://pedex.tudominio.com/health          # liveness: 200
curl https://pedex.tudominio.com/health/ready    # readiness: DB + APIs externas
```

## 6. Compilar la app en el Mac

`EXPO_PUBLIC_BACKEND_URL` se lee **en tiempo de build** (el default
`http://127.0.0.1:3000` apuntaría al propio teléfono):

```bash
cd PejeDex/PejeDex
EXPO_PUBLIC_BACKEND_URL=https://pedex.tudominio.com npx expo run:ios
# o build de release (EAS / xcodebuild) con la misma variable de entorno
```

Con certificado válido (Let's Encrypt) **no hace falta excepción ATS** en
`app.json`.

## 7. Operación

- **Logs**: `docker compose -f compose.prod.yaml logs -f backend`
- **Actualizar**: `git pull && docker compose -f compose.prod.yaml up -d --build`
- **Backups** (recomendado, cron diario):
  ```bash
  docker exec pejedex-db pg_dump -U pejedex pejedex | gzip > backup_$(date +%F).sql.gz
  ```
- **Una sola instancia**: el rate limit y la caché L1 son en memoria. Si algún
  día escala a varias réplicas, moverlos a un store compartido (Redis/Postgres).
- **Recursos**: el servicio idle usa ~50-100 MB RAM; el build usa el pico de
  RAM de la instancia (en 24 GB ARM sobra; en un micro AMD de 1 GB, añade swap
  antes de `--build`).