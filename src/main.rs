mod api;
use axum::{Router, routing::{get}};
use api::health::{HEALTH_ROUTE, health};


#[tokio::main]
async fn main(){
    let app:Router<()>= Router::new().route(HEALTH_ROUTE, get(health));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();

    println!("Servidor iniciado en http://127.0.0.1:3000");

    axum::serve(listener, app).await.unwrap();

}



