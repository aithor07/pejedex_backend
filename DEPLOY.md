# Despliegue en Google Cloud (Always Free)

Stack: **Caddy (HTTPS) → backend Rust → Postgres**. Solo Caddy escucha
80/443; el backend y la base de datos viven en la red interna de compose.

Despliegue real usado: **GCP Compute Engine `e2-micro` en `us-west1`** (la
única región con e2-micro Always Free), Debian 13, disco estándar (30 GB
gratis), IP pública efímera + subdominio **DuckDNS** para el certificado.

> Nota: Oracle Cloud se descartó (sin capacidad en Madrid). En GCP el
> e2-micro tiene 1 GB de RAM: el build de la imagen **no** se hace en la VM
> (se precarga la imagen compilada en la PC), y se añade swap.

## 1. La instancia

- Región elegible Always Free: `us-west1` / `us-central1` / `us-east1`.
- Máquina: **e2-micro** (0.25–1 GB RAM, 2 vCPU compartidos), imagen **Debian 13**.
- Disco: **standard persistent disk** (el free tier es 30 GB de disco estándar;
  el pd-ssd de 10 GB ya factura). En la estimación, disco **USD0.00**; la línea
  de la instancia muestra el precio de lista pero el e2-micro + crédito de
  prueba ⇒ cargo real **USD0.00**.
- Firewall (consola → VPC → firewall, o casillas del asistente): TCP **80** y
  **443** desde 0.0.0.0/0. SSH 22 ya existe.
- **NO abras el 3000 ni el 5432**: el backend solo se alcanza desde Caddy.
- IP pública: anótala (cambiará si recreas la instancia; con DuckDNS basta
  actualizar el registro A).

### Clave SSH

El asistente de creación no tiene campo de clave: se inyecta después, con
Cloud Shell (o `gcloud compute instances add-metadata`):

```bash
gcloud compute instances add-metadata instance-YYYYMMDD-NNNNNN \
  --zone=us-west1-b --project=PROJECT_ID \
  --metadata "ssh-keys=aithor:ssh-ed25519 AAAA...tu-clave...="
```

(El valor `ssh-keys` no admite espacios en el comentario: omítelo.)

## 2. DNS (DuckDNS, gratis)

1. Cuenta en duckdns.org (login con Google/GitHub) → *add domain*
   `pejedex-backend` ⇒ `pejedex-backend.duckdns.org` (5 dominios gratis).
2. Apunta el registro a la IP pública, vía API de update (o el botón *update ip*):

```bash
curl "https://www.duckdns.org/update?domains=pejedex-backend&token=TU_TOKEN&ip=IP_PUBLICA"
# ⇒ OK
```

Sin dominio, Caddy usaría certificados autofirmados (la app iOS necesitaría
instalar la CA). Con DuckDNS + Let's Encrypt, iOS reconoce el certificado sin
pasos extra.

## 3. Preparar el servidor

```bash
ssh -i ~/.ssh/TU_CLAVE aithor@IP_PUBLICA

# Swap de 2 GB: la VM tiene 1 GB y el build/pulls lo aprietan
sudo fallocate -l 2G /swapfile && sudo chmod 600 /swapfile
sudo mkswap /swapfile && sudo swapon /swapfile
echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab

# Docker + compose v2 (Debian 13: paquete `docker-compose`, plugin v2)
sudo apt-get update && sudo apt-get install -y docker.io docker-compose
sudo systemctl enable --now docker
sudo usermod -aG docker $USER   # reabrir la sesión para usarlo sin sudo
```

## 4. Imagen: compilar en la PC y precargar

La VM (1 GB) no compila: la imagen se construye en la PC (mismo arq. x86_64)
y se transfiere por SSH:

```bash
# En la PC (repo pejedex_backend)
docker build -t pejedex-backend:latest .
docker save pejedex-backend:latest | ssh -i ~/.ssh/TU_CLAVE aithor@IP_PUBLICA 'docker load'
```

`compose.prod.yaml` fija `image: pejedex-backend:latest` en el servicio
`backend`: en el servidor se precarga y `up` **sin `--build`** la reutiliza;
en local `build` la regenera.

## 5. Configurar y arrancar

```bash
# En la VM
mkdir -p ~/pejedex && cd ~/pejedex
# copiar aquí compose.prod.yaml y Caddyfile del repo
cat > .env <<EOF
DB_PASSWORD=$(openssl rand -hex 24)
ADMIN_TOKEN=$(openssl rand -hex 32)
SITE_ADDRESS=pejedex-backend.duckdns.org
EOF
chmod 600 .env
docker compose -f compose.prod.yaml up -d
docker compose -f compose.prod.yaml ps
```

- `DB_PASSWORD`: protégelo; es la contraseña de Postgres.
- `ADMIN_TOKEN`: opcional. Sin él `/admin/*` no se monta (404). Con él,
  revoca dispositivos con `POST /admin/devices/{uuid}/revoke` +
  `Authorization: Bearer <ADMIN_TOKEN>`.
- `SITE_ADDRESS`: el dominio DuckDNS (default `localhost` = autofirmado).

Caddy pide el certificado Let's Encrypt al arrancar (necesita DNS ya apuntando
y 80 abierto). Verifica:

```bash
curl https://pejedex-backend.duckdns.org/health          # liveness: 200
curl https://pejedex-backend.duckdns.org/health/ready    # readiness: DB + APIs externas
```

Ojo al probar `dashboard`: con coordenadas **interiores** (p. ej. Madrid)
Open-Meteo Marine no devuelve oleaje y el backend falla cerrado con 502
(comportamiento correcto: el oleaje es crítico). Usa coordenadas de costa.

## 6. Compilar la app en el Mac

`EXPO_PUBLIC_BACKEND_URL` se lee **en tiempo de build** (el default
`http://127.0.0.1:3000` apuntaría al propio teléfono):

```bash
cd PejeDex/PejeDex
EXPO_PUBLIC_BACKEND_URL=https://pejedex-backend.duckdns.org npx expo run:ios
# o build de release (EAS / xcodebuild) con la misma variable de entorno
```

Con certificado válido (Let's Encrypt) **no hace falta excepción ATS** en
`app.json`.

## 7. Operación

- **Logs**: `docker compose -f compose.prod.yaml logs -f backend`
- **Actualizar**: recompilar la imagen en la PC → `docker save | ssh docker load`
  → `docker compose -f compose.prod.yaml up -d` (sin `--build`).
- **Backups** (recomendado, cron diario):
  ```bash
  docker exec pejedex-db pg_dump -U pejedex pejedex | gzip > backup_$(date +%F).sql.gz
  ```
- **Una sola instancia**: el rate limit y la caché L1 son en memoria. Si algún
  día escala a varias réplicas, moverlos a un store compartido (Redis/Postgres).
- **DNS automático**: un cron horario (`~/pejedex/update-dns.sh`) lee la IP
  externa de la VM desde el metadata server de GCP y actualiza el registro A
  de DuckDNS (token en `.env`). cubre el caso de IP efímera tras un
  stop/start de la instancia. Log: `~/pejedex/dns-update.log`.
- **Recursos**: idle ~100-200 MB RAM; con 1 GB de RAM añade swap (paso 3) y no
  compiles en la VM.