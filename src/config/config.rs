use std::env;

pub struct Config {
    pub server_host: String,
    pub server_port: u16,
    pub database_url: String,
    /// Token de administración para el endpoint de revocación (`/admin/*`).
    /// Opcional: si falta o viene vacío, la ruta de administración no se
    /// monta (cualquier llamada → 404); nunca queda un endpoint de admin
    /// abierto por descuido.
    pub admin_token: Option<String>,
    /// Indica que la aplicación está detrás de un reverse proxy de confianza
    /// que añade la IP real del cliente como última entrada de
    /// `X-Forwarded-For`. Sin esta bandera la cabecera se ignora por completo
    /// y solo se usa la IP de la conexión (`ConnectInfo`): exponer el puerto
    /// directamente con `TRUST_PROXY=true` permitiría falsificar la IP y
    /// evadir el rate limit.
    pub trust_proxy: bool,
}

impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        //Cargar el archivo .env
        dotenvy::dotenv().ok();

        //Obtener las variables de entorno
        let server_host = env::var("SERVER_HOST")?;

        let server_port = env::var("SERVER_PORT")?.parse::<u16>()?;

        let database_url = env::var("DATABASE_URL")?;

        //Opcional: sin ADMIN_TOKEN el endpoint de administración no se monta.
        //Una variable vacía se trata como ausente.
        let admin_token = env::var("ADMIN_TOKEN")
            .ok()
            .filter(|token| !token.is_empty());

        //Solo se confía en X-Forwarded-For si se declara explícitamente.
        //Cualquier valor ausente o distinto de 1/true/yes deja la confianza
        //desactivada (valor seguro por defecto).
        let trust_proxy = env::var("TRUST_PROXY")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false);

        //Construir la configuracion
        let config = Self {
            server_host,
            server_port,
            database_url,
            admin_token,
            trust_proxy,
        };

        //Una Config solo es valida si pasa validate()
        config.validate()?;

        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.server_port == 0 {
            return Err("El puerto no puede ser 0".to_string());
        }
        //El token de administración no se valida por longitud aquí para no
        //romper despliegues existentes, pero se avisa si es corto: la ruta
        //de revocación no tiene límite de intentos.
        if self
            .admin_token
            .as_deref()
            .is_some_and(|token| token.len() < 32)
        {
            tracing::warn!(
                "ADMIN_TOKEN tiene menos de 32 caracteres; usa al menos 256 bits de entropía \
                 (p. ej. `openssl rand -hex 32`)"
            );
        }
        Ok(())
    }
}
