//! AES-256-GCM box for broker credentials and user secrets (key: `KWN_MASTER_KEY`).

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

pub const MASTER_KEY_ENV: &str = "KWN_MASTER_KEY";

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("{MASTER_KEY_ENV} is not set (generate one with: openssl rand -base64 32)")]
    MissingKey,
    #[error(
        "{MASTER_KEY_ENV} must be base64 of exactly 32 bytes (generate one with: openssl rand -base64 32)"
    )]
    InvalidKey,
    #[error("secret could not be decrypted (wrong {MASTER_KEY_ENV} or corrupt data)")]
    Decrypt,
}

#[derive(Clone)]
pub struct SecretBox(Aes256Gcm);

/// `(nonce, ciphertext)` as stored in `nonce` / `ciphertext` columns.
pub type Sealed = (Vec<u8>, Vec<u8>);

impl SecretBox {
    pub fn from_base64(key: &str) -> Result<Self, CryptoError> {
        let raw = STANDARD
            .decode(key.trim())
            .map_err(|_| CryptoError::InvalidKey)?;
        if raw.len() != 32 {
            return Err(CryptoError::InvalidKey);
        }
        Ok(Self(Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&raw))))
    }

    pub fn from_env() -> Result<Self, CryptoError> {
        match std::env::var(MASTER_KEY_ENV) {
            Ok(v) if !v.trim().is_empty() => Self::from_base64(&v),
            _ => Err(CryptoError::MissingKey),
        }
    }

    pub fn seal(&self, plaintext: &[u8]) -> Sealed {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ct = self
            .0
            .encrypt(&nonce, plaintext)
            .expect("AES-GCM encryption of in-memory data cannot fail");
        (nonce.to_vec(), ct)
    }

    pub fn open(&self, nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if nonce.len() != 12 {
            return Err(CryptoError::Decrypt);
        }
        self.0
            .decrypt(Nonce::from_slice(nonce), ciphertext)
            .map_err(|_| CryptoError::Decrypt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> String {
        STANDARD.encode([7u8; 32])
    }

    #[test]
    fn roundtrip_with_fresh_nonce_each_time() {
        let b = SecretBox::from_base64(&key()).unwrap();
        let (n1, c1) = b.seal(b"s3cret");
        let (n2, c2) = b.seal(b"s3cret");
        assert_ne!(n1, n2);
        assert_ne!(c1, c2);
        assert_eq!(b.open(&n1, &c1).unwrap(), b"s3cret");
    }

    #[test]
    fn tampering_and_wrong_key_fail() {
        let b = SecretBox::from_base64(&key()).unwrap();
        let (n, mut c) = b.seal(b"x");
        c[0] ^= 1;
        assert!(matches!(b.open(&n, &c), Err(CryptoError::Decrypt)));
        let other = SecretBox::from_base64(&STANDARD.encode([8u8; 32])).unwrap();
        let (n, c) = b.seal(b"x");
        assert!(other.open(&n, &c).is_err());
    }

    #[test]
    fn invalid_key_names_the_variable() {
        for bad in ["", "not base64!!", &STANDARD.encode([1u8; 16])] {
            let e = SecretBox::from_base64(bad).err().unwrap().to_string();
            assert!(e.contains("KWN_MASTER_KEY"), "{e}");
        }
    }
}
