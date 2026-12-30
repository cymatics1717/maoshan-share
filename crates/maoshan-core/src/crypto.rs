//! Identity, signing and per-transfer encrypted chunk framing.
//!
//! Security model (v1):
//! * Each device owns a persistent Ed25519 identity keypair (seed file, 0600).
//!   The SHA-256 fingerprint of the public key is shown to the user and
//!   pinned on first sight (TOFU); every announce/meta is signed.
//! * Each transfer derives a fresh session key from an ephemeral X25519 ECDH
//!   handshake between sender and receiver; chunks are ChaCha20-Poly1305
//!   encrypted with a per-chunk nonce and AAD bound to (transfer, seq).
//! * When a zenohd router with TLS is used, the Zenoh transport itself is
//!   additionally TLS-encrypted (configure `tls/...` in the zenoh config).

use crate::CoreError;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const CHUNK_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Identity {
    signing: SigningKey,
}

impl Identity {
    /// Load a 32-byte seed from `path` or create-and-persist a new identity.
    pub fn load_or_create(path: &Path) -> Result<Self, CoreError> {
        if let Ok(raw) = std::fs::read(path) {
            if raw.len() == 32 {
                let mut seed = [0u8; 32];
                seed.copy_from_slice(&raw);
                return Ok(Identity {
                    signing: SigningKey::from_bytes(&seed),
                });
            }
        }
        let mut seed = [0u8; 32];
        fill_random(&mut seed)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, seed)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Identity {
            signing: SigningKey::from_bytes(&seed),
        })
    }

    /// Deterministic identity for tests / ephemeral sessions.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Identity {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.signing.verifying_key().as_bytes()
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(self.public_key_bytes())
    }

    pub fn fingerprint(&self) -> String {
        fingerprint_of(&self.public_key_bytes())
    }

    pub fn sign(&self, msg: &[u8]) -> String {
        B64.encode(self.signing.sign(msg).to_bytes())
    }
}

pub fn fingerprint_of(pubkey: &[u8]) -> String {
    hex::encode(Sha256::digest(pubkey))
}

pub fn verify(pubkey_b64: &str, msg: &[u8], signature_b64: &str) -> bool {
    let Ok(pk) = B64.decode(pubkey_b64) else {
        return false;
    };
    let Ok(pk) = <[u8; 32]>::try_from(pk.as_slice()) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else {
        return false;
    };
    let Ok(sig_bytes) = B64.decode(signature_b64) else {
        return false;
    };
    let Ok(sig_bytes) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    vk.verify_strict(msg, &Signature::from_bytes(&sig_bytes))
        .is_ok()
}

/// Timestamp-free random fill (OS RNG; WebCrypto on WASM via getrandom/js).
pub fn fill_random(buf: &mut [u8]) -> Result<(), CoreError> {
    getrandom::getrandom(buf).map_err(|e| CoreError::Crypto(e.to_string()))
}

/// Ephemeral X25519 keypair for one transfer handshake.
pub struct EphemeralKey {
    secret: x25519_dalek::StaticSecret,
}

impl EphemeralKey {
    pub fn generate() -> Result<Self, CoreError> {
        let mut bytes = [0u8; 32];
        fill_random(&mut bytes)?;
        Ok(EphemeralKey {
            secret: x25519_dalek::StaticSecret::from(bytes),
        })
    }

    pub fn public_b64(&self) -> String {
        B64.encode(x25519_dalek::PublicKey::from(&self.secret).to_bytes())
    }

    /// Derive the 32-byte ChaCha20-Poly1305 session key.
    pub fn session_key(&self, peer_pubkey_b64: &str, tid: &str) -> Result<[u8; 32], CoreError> {
        let raw = B64
            .decode(peer_pubkey_b64)
            .map_err(|e| CoreError::Crypto(e.to_string()))?;
        let raw = <[u8; 32]>::try_from(raw.as_slice())
            .map_err(|_| CoreError::Crypto("bad x25519 public key".into()))?;
        let peer = x25519_dalek::PublicKey::from(raw);
        let shared = self.secret.diffie_hellman(&peer);
        let mut h = Sha256::new();
        h.update(shared.as_bytes());
        h.update(b"|maoshan-v1|");
        h.update(tid.as_bytes());
        let out: [u8; 32] = h.finalize().into();
        Ok(out)
    }
}

fn chunk_nonce(seq: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&seq.to_be_bytes());
    n
}

fn aad(tid: &str, seq: u32) -> Vec<u8> {
    format!("maoshan-v1:{tid}:{seq}").into_bytes()
}

/// Encrypt one chunk: output = nonce(12) || ciphertext+tag.
pub fn encrypt_chunk(
    key: &[u8; 32],
    tid: &str,
    seq: u32,
    plaintext: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = chunk_nonce(seq);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad(tid, seq),
            },
        )
        .map_err(|e| CoreError::Crypto(e.to_string()))?;
    let mut out = Vec::with_capacity(12 + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt one chunk produced by [`encrypt_chunk`].
pub fn decrypt_chunk(
    key: &[u8; 32],
    tid: &str,
    seq: u32,
    payload: &[u8],
) -> Result<Vec<u8>, CoreError> {
    if payload.len() < 12 {
        return Err(CoreError::Crypto("chunk too short".into()));
    }
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .decrypt(
            Nonce::from_slice(&payload[..12]),
            Payload {
                msg: &payload[12..],
                aad: &aad(tid, seq),
            },
        )
        .map_err(|e| CoreError::Crypto(format!("decrypt chunk {seq}: {e}")))
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_sign_verify_and_fingerprint() {
        let id = Identity::from_seed([7u8; 32]);
        let sig = id.sign(b"hello");
        assert!(verify(&id.public_key_b64(), b"hello", &sig));
        assert!(!verify(&id.public_key_b64(), b"hellp", &sig));
        assert_eq!(id.fingerprint().len(), 64);
        assert_eq!(id.fingerprint(), fingerprint_of(&id.public_key_bytes()));
    }

    #[test]
    fn ephemeral_session_both_sides_agree_and_chunks_roundtrip() {
        let a = EphemeralKey::generate().unwrap();
        let b = EphemeralKey::generate().unwrap();
        let ka = a.session_key(&b.public_b64(), "tid-1").unwrap();
        let kb = b.session_key(&a.public_b64(), "tid-1").unwrap();
        assert_eq!(ka, kb);
        let ct = encrypt_chunk(&ka, "tid-1", 3, b"payload-bytes").unwrap();
        assert_ne!(ct, b"payload-bytes");
        assert_eq!(
            decrypt_chunk(&kb, "tid-1", 3, &ct).unwrap(),
            b"payload-bytes"
        );
        // Wrong seq / tid must fail authentication.
        assert!(decrypt_chunk(&kb, "tid-1", 4, &ct).is_err());
        assert!(decrypt_chunk(&kb, "tid-2", 3, &ct).is_err());
    }
}
