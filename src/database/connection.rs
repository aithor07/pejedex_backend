use sqlx::{postgres::PgPoolOptions, PgPool};

pub async fn create_pool(database_url: &str) -> Result<PgPool, sqlx::Error> {
    //Crea un pool de conexiones
    PgPoolOptions::new()
        //Limita las conexiones a 10
        .max_connections(10)
        //Se conecta a la BBDD por la url
        .connect(database_url)
        //await ya que no es un proceso instantaneo, puede tardar y debemos esperar sin hacer nada mas
        .await
}

