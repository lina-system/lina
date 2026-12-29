// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A single HTTP/1.1 exchange per connection. Never follow a redirect with a node token.

use crate::json::invalid;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const MAX_BODY: usize = 4 * 1024 * 1024;
// Assignments can include multiple base64 predecessor files, skills and secrets.
const MAX_POLL: usize = 128 * 1024 * 1024;

pub struct Response {
    pub status: u16,
    pub body: String,
    pub digest: Option<String>,
    pub outcome: Option<String>,
}

pub fn post(
    addr: SocketAddr,
    token: &str,
    path: &str,
    claim: Option<&str>,
    body: &str,
    timeout: Duration,
) -> io::Result<Response> {
    let deadline = Instant::now() + timeout;
    let mut socket = TcpStream::connect_timeout(&addr, timeout)?;
    socket.set_write_timeout(Some(timeout))?;
    let header = claim
        .map(|id| format!("X-Lina-Claim: {id}\r\n"))
        .unwrap_or_default();
    let request = format!(
        concat!(
            "POST /api/lina/node{} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{}",
            "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}"
        ),
        path,
        addr,
        token,
        header,
        body.len(),
        body
    );
    socket.write_all(request.as_bytes())?;
    let limit = if path == "/poll" { MAX_POLL } else { MAX_BODY };
    read_response(BufReader::new(Deadline(socket, deadline)), limit)
}

struct Deadline(TcpStream, Instant);
impl Read for Deadline {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = self
            .1
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.0.set_read_timeout(Some(left))?;
        self.0.read(bytes)
    }
}

fn read_response(mut reader: impl BufRead, limit: usize) -> io::Result<Response> {
    let mut budget = 32768;
    let status_line = line(&mut reader, &mut budget)?;
    let mut parts = status_line.split_ascii_whitespace();
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(invalid());
    }
    let code = parts.next().ok_or_else(invalid)?;
    if code.len() != 3 {
        return Err(invalid());
    }
    let status = code.parse::<u16>().map_err(|_| invalid())?;
    let (mut length, mut chunked, mut digest, mut outcome) = (None, false, None, None);
    loop {
        let header = line(&mut reader, &mut budget)?;
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').ok_or_else(invalid)?;
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(invalid());
        }
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" if length.is_none() && !chunked => {
                length = Some(value.parse::<usize>().map_err(|_| invalid())?)
            }
            "transfer-encoding"
                if length.is_none() && !chunked && value.eq_ignore_ascii_case("chunked") =>
            {
                chunked = true
            }
            "x-lina-end-digest" if digest.is_none() => digest = Some(value.to_string()),
            "x-lina-end-outcome" if outcome.is_none() => outcome = Some(value.to_string()),
            "content-length" | "transfer-encoding" | "x-lina-end-digest" | "x-lina-end-outcome" => {
                return Err(invalid());
            }
            _ => (),
        }
    }
    let mut bytes = Vec::new();
    if status == 204 {
        if chunked || length.is_some_and(|n| n != 0) {
            return Err(invalid());
        }
    } else if chunked {
        loop {
            let size = line(&mut reader, &mut budget)?;
            let n = usize::from_str_radix(size.split(';').next().unwrap(), 16)
                .map_err(|_| invalid())?;
            if n == 0 {
                while !line(&mut reader, &mut budget)?.is_empty() {}
                break;
            }
            append(&mut reader, &mut bytes, n, limit)?;
            if !line(&mut reader, &mut budget)?.is_empty() {
                return Err(invalid());
            }
        }
    } else if let Some(n) = length {
        append(&mut reader, &mut bytes, n, limit)?;
    } else {
        reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(invalid());
        }
    }
    Ok(Response {
        status,
        body: String::from_utf8(bytes).map_err(|_| invalid())?,
        digest,
        outcome,
    })
}

fn line(reader: &mut impl BufRead, budget: &mut u64) -> io::Result<String> {
    let mut text = String::new();
    let n = reader.take(*budget).read_line(&mut text)?;
    *budget -= n as u64;
    if !text.ends_with("\r\n") {
        return Err(invalid());
    }
    text.truncate(n - 2);
    Ok(text)
}

fn append(reader: &mut impl Read, bytes: &mut Vec<u8>, n: usize, limit: usize) -> io::Result<()> {
    let pos = bytes.len();
    if n > limit - pos {
        return Err(invalid());
    }
    if reader.take(n as u64).read_to_end(bytes)? != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[test]
fn a_partial_or_ambiguous_response_is_never_an_acknowledgement() {
    for bad in [
        "Content-Length: 4\r\n\r\nok",
        "Content-Length: 0\r\nContent-Length: 1\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n2\r\nok\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n0\r\n\r\n",
    ] {
        assert!(read_response(format!("HTTP/1.1 200 OK\r\n{bad}").as_bytes(), MAX_BODY).is_err());
    }
    assert_eq!(
        read_response(
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"[..],
            MAX_BODY
        )
        .unwrap()
        .body,
        "{}"
    );
}
