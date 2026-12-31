// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::io;

pub use lina_contract::uuid::Uuid;
pub(crate) use lina_contract::uuid::random;

use crate::digest::hex;

/// 256 random bits in hex, for a session token or a ticket.
pub fn random_token() -> io::Result<String> {
    let mut bytes = [0; 32];
    random(&mut bytes)?;
    Ok(hex(&bytes))
}
