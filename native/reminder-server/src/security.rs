//! Quem pode falar com o servidor local (`server/security.py`).
//!
//! Conexões da própria máquina passam direto; as de outros aparelhos precisam
//! do token de sincronização (`Authorization: Bearer <token>`). O servidor
//! guarda só `hex(SHA-256(token))`.

use sha2::{Digest, Sha256};

pub fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost") || host.starts_with("127.") || host.starts_with("::ffff:127.")
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// `header.partition(" ")`: esquema antes do primeiro espaço, token (sem
/// espaços nas pontas) depois dele.
pub fn bearer_token(header: Option<&str>) -> Option<String> {
    let header = header.unwrap_or("");
    let (scheme, token) = match header.find(' ') {
        Some(index) => (&header[..index], &header[index + 1..]),
        None => (header, ""),
    };
    let token = token.trim();
    if scheme.to_lowercase() != "bearer" || token.is_empty() {
        return None;
    }
    Some(token.to_string())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// O token do header confere com o hash guardado no pareamento.
pub fn token_matches(header: Option<&str>, auth_hash: Option<&str>) -> bool {
    match (bearer_token(header), auth_hash) {
        (Some(token), Some(expected)) if !expected.is_empty() => {
            constant_time_eq(hash_token(&token).as_bytes(), expected.as_bytes())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_inclui_ipv4_mapeado() {
        for host in ["127.0.0.1", "127.0.0.2", "::1", "localhost", "::ffff:127.0.0.1"] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["192.168.1.5", "10.0.2.2", "", "::ffff:192.168.0.1", "128.0.0.1"] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn bearer_como_o_partition_do_python() {
        assert_eq!(bearer_token(Some("Bearer abc")).as_deref(), Some("abc"));
        assert_eq!(bearer_token(Some("bearer   abc  ")).as_deref(), Some("abc"));
        assert_eq!(bearer_token(Some("Bearer  abc")).as_deref(), Some("abc"));
        assert_eq!(bearer_token(Some("Bearer\tabc")), None);
        assert_eq!(bearer_token(Some("Basic abc")), None);
        assert_eq!(bearer_token(Some("Bearer ")), None);
        assert_eq!(bearer_token(None), None);
    }

    #[test]
    fn token_confere_com_o_hash() {
        let token = "t0k3n";
        let hash = hash_token(token);
        assert!(token_matches(Some(&format!("Bearer {token}")), Some(&hash)));
        assert!(!token_matches(Some("Bearer outro"), Some(&hash)));
        assert!(!token_matches(Some(&format!("Bearer {token}")), None));
    }
}
