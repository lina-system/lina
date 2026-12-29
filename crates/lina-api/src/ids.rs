// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::fmt;
use std::fs::File;
use std::io::{self, Read};

use crate::digest::sha256;

/// A UUID in the notation of `contracts/openapi/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid(u128);

impl Uuid {
    pub(crate) const NIL: Self = Self(0);

    pub fn random() -> io::Result<Self> {
        let mut bytes = [0; 16];
        random(&mut bytes)?;
        Ok(Self::stamped(bytes))
    }

    /// A record made from another keeps its id when the journal is replayed.
    pub(crate) fn derived(kind: &str, from: Self, number: u64) -> Self {
        let hash = sha256(format!("{kind}/{from}/{number}").as_bytes());
        Self::stamped(std::array::from_fn(|i| hash[i]))
    }

    fn stamped(bytes: [u8; 16]) -> Self {
        let bits = u128::from_be_bytes(bytes);
        Self(bits & !(0xf << 76) & !(3 << 62) | 4 << 76 | 2 << 62)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hyphens = [8, 13, 18, 23];
        let valid = text.len() == 36
            && text.bytes().enumerate().all(|(i, byte)| {
                if hyphens.contains(&i) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            });
        valid
            .then(|| u128::from_str_radix(&text.replace('-', ""), 16).ok())
            .flatten()
            .map(Self)
    }

    /// In network order, as a claim is hashed.
    pub(crate) fn bytes(self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    /// 32 lowercase hex digits, as message ids carry it.
    pub fn simple(self) -> String {
        format!("{:032x}", self.0)
    }

    pub(crate) fn from_simple(text: &str) -> Option<Self> {
        let valid = text.len() == 32
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        valid
            .then(|| u128::from_str_radix(text, 16).ok())
            .flatten()
            .map(Self)
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = self.simple();
        write!(
            f,
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    }
}

pub(crate) fn random(bytes: &mut [u8]) -> io::Result<()> {
    File::open("/dev/urandom")?.read_exact(bytes)
}

/// 256 random bits in hex, for a session token or a ticket.
pub fn random_token() -> io::Result<String> {
    let mut bytes = [0; 32];
    random(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
