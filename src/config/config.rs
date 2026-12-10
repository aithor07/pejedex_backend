use std::env;



pub struct Config {
    pub server_host: String,
    pub server_port: u16,
    pub database_url: String


}


impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>>{
        //Cargar el archivo .env 
        dotenvy::dotenv().ok();

        //Obtener las variables de entorno
        let server_host = env::var("SERVER_HOST")?;
        
        let server_port = env::var("SERVER_PORT")?.parse::<u16>()?;

        let database_url = env::var("DATABASE_URL")?;

        //Construir la configuracion
        let config = Self {
            server_host,
            server_port,
            database_url
        };

        //Una Config solo es valida si pasa validate()
        config.validate()?;

        Ok(config)


    }

    pub fn validate(&self) -> Result<(), String>{
        if self.server_port == 0 {
            return Err("El puerto no puede ser 0".to_string());
        }
        Ok(())
    }
}