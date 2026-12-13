mod api;
mod config;

mod database;
mod state;

use config::config::Config;
use axum::{Router, routing::{get}};
use api::health::{HEALTH_ROUTE, health};
use database::connection::create_pool;
use state::AppState;


#[tokio::main]
async fn main(){
    //Crea la config leyendo el env
    let config = Config::from_env().expect("Error cargando la configuración");
    //Inicializamos la db o lanzamos error con mensaje
    let db = create_pool(&config.database_url).await.expect("Error conectando con la base de datos");
    //Inicializar cliente Reqwest
    let client = reqwest::Client::new();
    //La db debe ser un estado ya que debemos compartirla entre todas las peticiones, hilos (con derive Clone) y evitar abrir conexiones por cada peticion.
    let state = AppState { db, client };
    //Router con nuestras rutas y funciones usando estado
    let router = Router::new().route(HEALTH_ROUTE, get(health)).with_state(state);
    //Direccion IP
    let address = format!("{}:{}", config.server_host, config.server_port);
    //Configuramos un listener en la direccion
    let listener = tokio::net::TcpListener::bind(&address).await.unwrap();

    println!("Servidor iniciado en {}:{}", config.server_host, config.server_port);
    //API lista escuchando en la direccion
    axum::serve(listener, router).await.unwrap();

}



