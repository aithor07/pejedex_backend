//! Autenticación de dispositivos: generación de tokens, utilidades de hash
//! y middleware que valida `Authorization: Bearer <token>` contra la DB.

pub mod admin;
pub mod middleware;
pub mod tokens;
