//! The end-to-end key between one phone and this desktop, and the sealing of what they say to each other through the server's pipe.
//!
//! At pairing the desktop puts an X25519 public key in the QR code (out of band: the camera, or a copy and paste); the phone answers with its
//! own public key through the server. Each side mixes its secret with the other's public key and the pairing session id, so both hold the same
//! 32 bytes and the server, which only ever saw the two public keys, does not. A server that swapped the phone's key would end up with a key the
//! real phone does not have: nothing it relays would open.
//!
//! The live remote screen (frames.json remoteScreen, "v2") seals every frame and every input with AES-256-GCM under a key derived from that
//! end-to-end key, the session and its nonce. Same derivation on the phone (RovaAndroidRN src/data/e2e.ts).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

type HmacSha256 = Hmac<Sha256>;

/// A new key pair for one pairing offer: (secret bytes, public key as base64url for the QR code).
pub fn key_pair() -> ([u8; 32], String) {
    let mut secret = [0u8; 32];
    rand::rng().fill_bytes(&mut secret);
    let public = PublicKey::from(&StaticSecret::from(secret));
    (secret, URL_SAFE_NO_PAD.encode(public.as_bytes()))
}

/// The pairing's end-to-end key (hex), from this side's secret, the other side's public key and the pairing session id.
pub fn shared_key(secret: &[u8; 32], peer_public: &str, pairing_session: &str) -> Option<String> {
    let peer: [u8; 32] = URL_SAFE_NO_PAD
        .decode(peer_public.trim())
        .ok()?
        .try_into()
        .ok()?;
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(peer));
    if !shared.was_contributory() {
        return None;
    }
    Some(hmac_hex(
        shared.as_bytes(),
        format!("wiqo-e2e:v1:{pairing_session}").as_bytes(),
    ))
}

/// The remote screen's sealing key for one session: (input signing key as hex, AES key).
pub fn remote_keys(e2e_key: &str, session: &str, nonce: &str) -> (String, [u8; 32]) {
    let signing = hmac_hex(
        e2e_key.as_bytes(),
        format!("wiqo-remote:v2:{session}:{nonce}").as_bytes(),
    );
    let mut seal = [0u8; 32];
    seal.copy_from_slice(&hmac_bytes(signing.as_bytes(), b"wiqo-remote-seal"));
    (signing, seal)
}

/// iv(12) + ciphertext + tag(16).
pub fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let mut iv = [0u8; 12];
    rand::rng().fill_bytes(&mut iv);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let body = cipher
        .encrypt(Nonce::from_slice(&iv), plain)
        .expect("AES-GCM seals any length");
    [iv.as_slice(), body.as_slice()].concat()
}

pub fn open(key: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < 12 + 16 {
        return None;
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(&sealed[..12]), &sealed[12..])
        .ok()
}

/// A sealed text line: "e." + base64(iv + ciphertext + tag).
pub fn seal_text(key: &[u8; 32], plain: &str) -> String {
    format!("e.{}", STANDARD.encode(seal(key, plain.as_bytes())))
}

pub fn open_text(key: &[u8; 32], line: &str) -> Option<String> {
    let raw = STANDARD.decode(line.strip_prefix("e.")?).ok()?;
    String::from_utf8(open(key, &raw)?).ok()
}

fn hmac_bytes(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    hex::encode(hmac_bytes(key, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same numbers as the phone's noble-curves code computes (RovaAndroidRN src/data/e2e.ts): a change on one side breaks this.
    #[test]
    fn matches_the_phone() {
        let a: [u8; 32] = std::array::from_fn(|i| i as u8 + 1);
        let b: [u8; 32] = std::array::from_fn(|i| i as u8 + 33);
        let b_public = URL_SAFE_NO_PAD.encode(PublicKey::from(&StaticSecret::from(b)).as_bytes());
        let e2e = shared_key(&a, &b_public, "s1").unwrap();
        assert_eq!(
            e2e,
            "88e85292c2fe677bb8fc19687243a46f07893eae65f2e88820d710b8d1a70dab"
        );
        let (signing, seal) = remote_keys(&e2e, "sess", "nonce");
        assert_eq!(
            signing,
            "5ec5f33873c31ff2181154fd52f6805d1fc3076947c465ac1155e105bc606583"
        );
        assert_eq!(
            hex::encode(seal),
            "8597f07a2d5b066b32326653bdaee8994ea46c43fa04cc06908e9c96639f4a39"
        );
    }

    #[test]
    fn both_sides_derive_the_same_key_and_seal_round_trips() {
        let (desktop, desktop_public) = key_pair();
        let (phone, phone_public) = key_pair();
        let a = shared_key(&desktop, &phone_public, "s1").unwrap();
        let b = shared_key(&phone, &desktop_public, "s1").unwrap();
        assert_eq!(a, b);
        let (_, seal_key) = remote_keys(&a, "sess", "nonce");
        let line = seal_text(&seal_key, "hello");
        assert_eq!(open_text(&seal_key, &line).as_deref(), Some("hello"));
        let (_, other) = remote_keys(&a, "sess", "other");
        assert!(open_text(&other, &line).is_none());
    }
}
