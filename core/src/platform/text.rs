use sha2::{Digest as _, Sha256};
use uuid::Uuid;

pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The same id for the same `key`, so that a row written for it can be found again and is written once.
pub(crate) fn derived_id(key: &[u8]) -> Uuid {
    let digest = Sha256::digest(key);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
