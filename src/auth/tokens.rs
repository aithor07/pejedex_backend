//! Generación y hash de tokens de dispositivo para la autenticación.
//!
//! El token son 256 bits (32 bytes) de entropía del CSPRNG del sistema
//! operativo, entregados al cliente en hexadecimal (64 caracteres) para
//! guardarse en SecureStore. El backend nunca almacena el token en claro:
//! solo su hash SHA-256 (32 bytes) en la columna `token_hash`.

use rand::RngCore;
use sha2::{Digest, Sha256};

/// Tamaño del token en bytes (256 bits).
pub const TOKEN_BYTES: usize = 32;

/// Longitud del token codificado en hexadecimal (2 chars por byte). Se usa
/// en el middleware de autenticación y en los tests.
pub const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;

/// Genera un token aleatorio de 256 bits codificado en hexadecimal
/// (64 caracteres). Usa el CSPRNG del sistema (`rand::rng()`), semillado
/// con la entropía del sistema operativo. Se entrega al dispositivo una
/// única vez, en la respuesta de `/api/register`.
pub fn generate_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    let mut rng = rand::rng();
    rng.fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

/// Calcula el hash SHA-256 de un token (su representación hexadecimal).
/// Devuelve 32 bytes listos para almacenarse en `token_hash BYTEA`.
pub fn hash_token(token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

/// Codifica bytes en hexadecimal minúsculo.
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Decodifica hexadecimal a bytes; solo se usa en tests.
    fn decode_hex(s: &str) -> Option<Vec<u8>> {
        if !s.len().is_multiple_of(2) {
            return None;
        }
        s.as_bytes()
            .chunks(2)
            .map(|pair| {
                let hi = char::from(pair[0]).to_digit(16)?;
                let lo = char::from(pair[1]).to_digit(16)?;
                Some(((hi << 4) | lo) as u8)
            })
            .collect()
    }

    #[test]
    fn generate_token_tiene_longitud_y_hex_minusculas() {
        let token = generate_token();
        assert_eq!(token.len(), TOKEN_HEX_LEN);
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn generate_token_codifica_32_bytes() {
        let token = generate_token();
        let bytes = decode_hex(&token).expect("el token debe ser hex válido");
        assert_eq!(bytes.len(), TOKEN_BYTES);
    }

    #[test]
    fn generate_token_no_se_repite() {
        let mut vistos = HashSet::new();
        for _ in 0..100 {
            assert!(
                vistos.insert(generate_token()),
                "dos tokens generados no deben coincidir"
            );
        }
    }

    #[test]
    fn hash_token_es_determinista() {
        assert_eq!(hash_token("token-de-prueba"), hash_token("token-de-prueba"));
    }

    #[test]
    fn hash_token_produce_32_bytes() {
        assert_eq!(hash_token("cualquier-cosa").len(), 32);
    }

    #[test]
    fn hash_token_coincide_con_vector_sha256_oficial() {
        // SHA-256("") y SHA-256("abc") son vectores de prueba públicos.
        assert_eq!(
            hex_encode(&hash_token("")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&hash_token("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hash_token_difiere_con_entradas_distintas() {
        assert_ne!(hash_token("aaa"), hash_token("bbb"));
    }

    #[test]
    fn round_trip_token_generado_es_estable() {
        let token = generate_token();
        assert_eq!(hash_token(&token), hash_token(&token));
        assert_ne!(hash_token(&token), hash_token(&generate_token()));
    }
}
