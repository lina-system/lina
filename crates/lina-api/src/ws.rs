// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The part of RFC 6455 that `/events` needs: small unfragmented frames.

use std::io::{self, Read, Write};

use crate::digest::{base64, sha1};
use crate::ids::random;

const TEXT: u8 = 1;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;
/// A batch holds at most 500 short events.
const LIMIT: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Close,
}

pub(crate) fn accept_key(key: &str) -> String {
    base64(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ))
}

pub(crate) fn new_key() -> io::Result<String> {
    let mut bytes = [0; 16];
    random(&mut bytes)?;
    Ok(base64(&bytes))
}

/// Only a client masks its frames.
pub(crate) fn write(out: &mut impl Write, frame: &Frame, client: bool) -> io::Result<()> {
    let (code, data): (u8, &[u8]) = match frame {
        Frame::Text(text) => (TEXT, text.as_bytes()),
        Frame::Ping(data) => (PING, data),
        Frame::Pong => (PONG, &[]),
        Frame::Close => (CLOSE, &[]),
    };
    write_raw(out, code, data, client)
}

pub(crate) fn pong(out: &mut impl Write, data: &[u8], client: bool) -> io::Result<()> {
    write_raw(out, PONG, data, client)
}

fn write_raw(out: &mut impl Write, code: u8, data: &[u8], client: bool) -> io::Result<()> {
    let masked = if client { 0x80 } else { 0 };
    let mut bytes = vec![0x80 | code];
    match data.len() {
        length @ 0..126 => bytes.push(masked | length as u8),
        length @ 126..65536 => {
            bytes.push(masked | 126);
            bytes.extend((length as u16).to_be_bytes());
        }
        length => {
            bytes.push(masked | 127);
            bytes.extend((length as u64).to_be_bytes());
        }
    }
    if client {
        let mut mask = [0; 4];
        random(&mut mask)?;
        bytes.extend(mask);
        bytes.extend(data.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m));
    } else {
        bytes.extend(data);
    }
    out.write_all(&bytes)
}

pub(crate) fn read(input: &mut impl Read, from_client: bool) -> io::Result<Frame> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut head = [0; 2];
    input.read_exact(&mut head)?;
    if head[0] & 0xf0 != 0x80 || (head[1] & 0x80 != 0) != from_client {
        return Err(invalid("an unsupported frame"));
    }
    let length = match head[1] & 0x7f {
        126 => {
            let mut bytes = [0; 2];
            input.read_exact(&mut bytes)?;
            u64::from(u16::from_be_bytes(bytes))
        }
        127 => {
            let mut bytes = [0; 8];
            input.read_exact(&mut bytes)?;
            u64::from_be_bytes(bytes)
        }
        length => u64::from(length),
    };
    let code = head[0] & 0x0f;
    if length > LIMIT || (code >= CLOSE && length > 125) {
        return Err(invalid("a frame is too large"));
    }
    let mut mask = [0; 4];
    if from_client {
        input.read_exact(&mut mask)?;
    }
    let mut data = vec![0; length as usize];
    input.read_exact(&mut data)?;
    for (byte, mask) in data.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    match code {
        TEXT => String::from_utf8(data)
            .map(Frame::Text)
            .map_err(|_| invalid("a frame is not text")),
        CLOSE => Ok(Frame::Close),
        PING => Ok(Frame::Ping(data)),
        PONG => Ok(Frame::Pong),
        _ => Err(invalid("an unsupported frame")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_of_every_length_form_survive_and_a_wrong_mask_is_refused() {
        for length in [0, 125, 126, 65535, 65536] {
            for client in [true, false] {
                let frame = Frame::Text("x".repeat(length));
                let mut wire = vec![];
                write(&mut wire, &frame, client).unwrap();
                assert_eq!(read(&mut wire.as_slice(), client).unwrap(), frame);
                assert!(read(&mut wire.as_slice(), !client).is_err());
            }
        }
        let huge = [0x81, 127, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert!(read(&mut huge.as_slice(), false).is_err());
    }
}
