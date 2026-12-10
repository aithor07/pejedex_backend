mod api;
mod config;
use config::config::Config;
use axum::{Router, routing::{get}};
use api::health::{HEALTH_ROUTE, health};


#[tokio::main]
async fn main(){

    let config = Config::from_env().expect("Error cargando la configuración");

    let app:Router<()>= Router::new().route(HEALTH_ROUTE, get(health));

    let address = format!("{}:{}", config.server_host, config.server_port);

    let listener = tokio::net::TcpListener::bind(&address).await.unwrap();

    println!("Servidor iniciado en {}:{}", config.server_host, config.server_port);

    axum::serve(listener, app).await.unwrap();

}



