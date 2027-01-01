// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One HTTP/1.1 request for each connection, read with fixed limits.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use crate::engine::Refusal;
use crate::json::Json;

const HEAD: u64 = 16 * 1024;
pub(crate) const BODY: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) struct Request {
    pub(crate) method: String,
    /// Decoded segments, so an escaped slash cannot change the route.
    pub(crate) path: Vec<String>,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
}

fn bad(message: &str) -> Refusal {
    Refusal::new(400, "invalid_request", message)
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = vec![];
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first != b'%' {
            bytes.push(*first);
            continue;
        }
        let digit = |byte: u8| (byte as char).to_digit(16);
        let [high, low, tail @ ..] = rest else {
            return None;
        };
        bytes.push((digit(*high)? * 16 + digit(*low)?) as u8);
        rest = tail;
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The first line and the headers, which requests and responses share.
pub(crate) fn read_head(reader: &mut impl BufRead) -> io::Result<(String, Vec<(String, String)>)> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut limited = reader.take(HEAD);
    let mut line = || {
        let mut line = String::new();
        limited.read_line(&mut line)?;
        match line.strip_suffix('\n') {
            Some(text) => Ok(text.strip_suffix('\r').unwrap_or(text).to_owned()),
            None if line.is_empty() => Err(io::ErrorKind::UnexpectedEof.into()),
            None => Err(invalid("the head is too long or cut off")),
        }
    };
    let first = line()?;
    let mut headers = vec![];
    loop {
        let text = line()?;
        if text.is_empty() {
            return Ok((first, headers));
        }
        let (name, value) = text
            .split_once(':')
            .ok_or_else(|| invalid("a broken header"))?;
        if name.is_empty() || name.contains(|c: char| c.is_whitespace()) {
            return Err(invalid("a broken header"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
}

impl Request {
    /// `None` when the peer left without sending a request.
    pub(crate) fn read(reader: &mut BufReader<TcpStream>) -> Option<Result<Self, Refusal>> {
        let (line, headers) = match read_head(reader) {
            Ok(head) => head,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return Some(Err(bad(&error.to_string())));
            }
            Err(_) => return None,
        };
        Some(Self::parse(&line, headers).ok_or_else(|| bad("a broken request line")))
    }

    fn parse(line: &str, headers: Vec<(String, String)>) -> Option<Self> {
        let mut words = line.split(' ');
        let (method, target, version) = (words.next()?, words.next()?, words.next()?);
        if words.next().is_some() || !version.starts_with("HTTP/1.") {
            return None;
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Some(Self {
            method: method.to_owned(),
            path: path
                .strip_prefix('/')?
                .split('/')
                .map(decode)
                .collect::<Option<_>>()?,
            query: query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    Some((decode(name)?, decode(value)?))
                })
                .collect::<Option<_>>()?,
            headers,
        })
    }

    /// The request a program in this process makes, without a connection.
    pub(crate) fn local(method: &str, target: &str) -> Option<Self> {
        Self::parse(&format!("{method} {target} HTTP/1.1"), vec![])
    }

    pub(crate) fn expect(&self, method: &str) -> Result<(), Refusal> {
        if self.method == method {
            return Ok(());
        }
        Err(Refusal::new(
            405,
            "method_not_allowed",
            format!("use {method}"),
        ))
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Whether the client has the version `etag` already.
    pub(crate) fn holds(&self, etag: &str) -> bool {
        self.header("if-none-match").is_some_and(|held| {
            held.split(',')
                .map(str::trim)
                .any(|held| held == "*" || held.strip_prefix("W/").unwrap_or(held) == etag)
        })
    }

    pub(crate) fn query(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn body(
        &self,
        reader: &mut BufReader<TcpStream>,
        limit: usize,
    ) -> Result<Json, Refusal> {
        json(&self.text(reader, limit)?)
    }

    pub(crate) fn text(
        &self,
        reader: &mut BufReader<TcpStream>,
        limit: usize,
    ) -> Result<String, Refusal> {
        String::from_utf8(self.bytes(reader, limit)?).map_err(|_| bad("the body is not UTF-8"))
    }

    pub(crate) fn bytes(
        &self,
        reader: &mut BufReader<TcpStream>,
        limit: usize,
    ) -> Result<Vec<u8>, Refusal> {
        if self.header("transfer-encoding").is_some() {
            return Err(Refusal::new(411, "length_required", "send Content-Length"));
        }
        let length: usize = self
            .header("content-length")
            .unwrap_or("0")
            .parse()
            .map_err(|_| bad("a broken Content-Length"))?;
        if length > limit {
            return Err(Refusal::new(413, "too_large", "the body is too large"));
        }
        let mut bytes = vec![0; length];
        reader
            .read_exact(&mut bytes)
            .map_err(|_| bad("the body is cut off"))?;
        Ok(bytes)
    }
}

pub(crate) fn json(text: &str) -> Result<Json, Refusal> {
    Json::parse(text).ok_or_else(|| bad("the body is not JSON"))
}

pub(crate) fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.set_nodelay(true)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

pub(crate) fn respond(stream: &mut TcpStream, status: u16, body: Option<&Json>) -> io::Result<()> {
    respond_tagged(stream, status, body, None)
}

/// `etag` names this version of the answer.
pub(crate) fn respond_tagged(
    stream: &mut TcpStream,
    status: u16,
    body: Option<&Json>,
    etag: Option<&str>,
) -> io::Result<()> {
    let etag = etag.map_or(String::new(), |etag| format!("ETag: {etag}\r\n"));
    let body = body.map(Json::to_string).unwrap_or_default();
    let kind = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let retry = if status == 503 {
        "Retry-After: 1\r\n"
    } else {
        ""
    };
    let length = if matches!(status, 204 | 304) {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", body.len())
    };
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\n{kind}{length}{etag}{retry}Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        reason(status)
    )
}

pub(crate) fn refuse(stream: &mut TcpStream, refusal: &Refusal) -> io::Result<()> {
    refuse_tagged(stream, refusal, None)
}

/// `etag` names the version that the client should have read.
pub(crate) fn refuse_tagged(
    stream: &mut TcpStream,
    refusal: &Refusal,
    etag: Option<&str>,
) -> io::Result<()> {
    let error = Json::object([
        ("code", refusal.code.into()),
        ("message", refusal.message.as_str().into()),
    ]);
    let body = Json::object([("error", error)]);
    respond_tagged(stream, refusal.status, Some(&body), etag)
}

/// Closing with unread input resets the connection, and the peer can lose the answer.
pub(crate) fn finish(mut stream: TcpStream) {
    let quiet = Some(Duration::from_millis(500));
    if stream.shutdown(Shutdown::Write).is_ok() && stream.set_read_timeout(quiet).is_ok() {
        let _ = io::copy(&mut (&mut stream).take(1024 * 1024), &mut io::sink());
    }
}
