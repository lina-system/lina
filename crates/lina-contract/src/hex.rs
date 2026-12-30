// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bytes as lowercase hex digits.

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A 32-byte hash. `from_str_radix` would also take a sign.
pub fn unhex(text: &str) -> Option<[u8; 32]> {
    let digit = |byte: u8| (byte as char).to_digit(16);
    let pairs = text.as_bytes().as_chunks::<2>();
    let bytes: Option<Vec<u8>> = (pairs.0.iter())
        .map(|[high, low]| Some((digit(*high)? * 16 + digit(*low)?) as u8))
        .collect();
    bytes?.try_into().ok().filter(|_| pairs.1.is_empty())
}
