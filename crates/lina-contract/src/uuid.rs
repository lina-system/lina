// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::fmt;
use std::fs::File;
use std::io::{self, Read};

use crate::digest::sha256;

/// A UUID in the notation of `contracts/openapi/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid(u128);

impl Uuid {
    /// All zeros, which no random or derived id is.
    pub const NIL: Self = Self(0);

    pub fn random() -> io::Result<Self> {
        let mut bytes = [0; 16];
        random(&mut bytes)?;
        Ok(Self::stamped(bytes))
    }

    /// A record made from another keeps its id when the journal is replayed.
    pub fn derived(kind: &str, from: Self, number: u64) -> Self {
        let hash = sha256(format!("{kind}/{from}/{number}").as_bytes());
        Self::stamped(std::array::from_fn(|i| hash[i]))
    }

    fn stamped(bytes: [u8; 16]) -> Self {
        let bits = u128::from_be_bytes(bytes);
        Self(bits & !(0xf << 76) & !(3 << 62) | 4 << 76 | 2 << 62)
    }

    pub fn parse(text: &str) -> Option<Self> {
        if text.len() != 36 {
            return None;
        }
        let mut bits = 0;
        for (i, byte) in text.bytes().enumerate() {
            match i {
                8 | 13 | 18 | 23 if byte == b'-' => {}
                8 | 13 | 18 | 23 => return None,
                _ => bits = bits << 4 | u128::from((byte as char).to_digit(16)?),
            }
        }
        Some(Self(bits))
    }

    /// In network order, as a claim is hashed.
    pub fn bytes(self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    /// 32 lowercase hex digits, as message ids carry it.
    pub fn simple(self) -> String {
        format!("{:032x}", self.0)
    }

    /// The reverse of [`Uuid::simple`].
    pub fn from_simple(text: &str) -> Option<Self> {
        let id = Self(u128::from_str_radix(text, 16).ok()?);
        // A sign, a capital or a missing zero would give one id a second name.
        (id.simple() == text).then_some(id)
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let part = |from: u32, digits: u32| self.0 >> from & ((1 << (digits * 4)) - 1);
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            part(96, 8),
            part(80, 4),
            part(64, 4),
            part(48, 4),
            part(0, 12)
        )
    }
}

/// Fills the bytes from the system's random source.
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    File::open("/dev/urandom")?.read_exact(bytes)
}
