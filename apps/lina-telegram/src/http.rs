// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! JSON calls to a service on this machine. There is no TLS here, so an address outside loopback is refused.

use crate::json::Json;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const CONNECT: Duration = Duration::from_secs(5);
/// 100 updates of the longest messages stay well below this.
const MAX_REPLY: u64 = 16 * 1024 * 1024;

/// Has no `Debug`, and its errors leave out the path, because the path can hold the bot token.
#[derive(Clone)]
pub struct Endpoint {
    addresses: Vec<SocketAddr>,
    host: String,
    path: String,
    headers: String,
}

#[derive(Debug)]
pub enum CallError {
    /// No connection was made, so the service cannot have acted on the call.
    NotSent(io::Error),
    /// The call left and no whole answer came back. The service may have acted on it.
    Lost(io::Error),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSent(error) => write!(f, "not sent: {error}"),
            Self::Lost(error) => write!(f, "answer lost: {error}"),
        }
    }
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    /// `Null` when the body is not JSON.
    pub body: Json,
}

impl Reply {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

impl Endpoint {
    pub fn new(url: &str) -> Result<Self, String> {
        let rest = url
            .strip_prefix("http://")
            .ok_or("address must start with http:// (no TLS in this build)")?;
        if rest.contains(|c: char| c.is_whitespace() || c.is_control() || "@?#".contains(c)) {
            return Err("address may hold only a host, a port and a path".into());
        }
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let has_port = host
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        let target = if has_port {
            host.to_owned()
        } else {
            format!("{host}:80")
        };
        let addresses: Vec<_> = target
            .to_socket_addrs()
            .map_err(|error| format!("cannot resolve {host}: {error}"))?
            .collect();
        if addresses.is_empty() || !addresses.iter().all(|address| address.ip().is_loopback()) {
            return Err(format!("{host} is not on this machine"));
        }
        Ok(Self {
            addresses,
            host: host.to_owned(),
            path: path.trim_end_matches('/').to_owned(),
            headers: String::new(),
        })
    }

    pub fn under(mut self, path: &str) -> Self {
        self.path.push_str(path);
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push_str(&format!("{name}: {value}\r\n"));
        self
    }

    /// `limit` bounds the exchange after the connection is made.
    pub fn post(&self, route: &str, body: &Json, limit: Duration) -> Result<Reply, CallError> {
        self.call("POST", route, &body.to_string(), limit)
    }

    pub fn get(&self, route: &str, limit: Duration) -> Result<Reply, CallError> {
        self.call("GET", route, "", limit)
    }

    fn call(
        &self,
        method: &str,
        route: &str,
        body: &str,
        limit: Duration,
    ) -> Result<Reply, CallError> {
        let stream = self.connect().map_err(CallError::NotSent)?;
        self.exchange(stream, method, route, body, Instant::now() + limit)
            .map_err(CallError::Lost)
    }

    fn connect(&self) -> io::Result<TcpStream> {
        let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
        for address in &self.addresses {
            match TcpStream::connect_timeout(address, CONNECT) {
                Ok(stream) => return Ok(stream),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn exchange(
        &self,
        mut stream: TcpStream,
        method: &str,
        route: &str,
        body: &str,
        until: Instant,
    ) -> io::Result<Reply> {
        let request = format!(
            "{method} {}/{route} HTTP/1.1\r\nHost: {}\r\n{}Content-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.path,
            self.host,
            self.headers,
            body.len(),
        );
        stream.set_write_timeout(Some(left(until)?))?;
        stream.write_all(request.as_bytes())?;
        read_reply(BufReader::new(Until { stream, until }.take(MAX_REPLY)))
    }
}

/// Bounds the whole answer. A socket timeout alone starts over with each byte.
struct Until {
    stream: TcpStream,
    until: Instant,
}

impl Read for Until {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(left(self.until)?))?;
        self.stream.read(buf)
    }
}

fn left(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(left)
    }
}

fn malformed(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn line(from: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    from.read_line(&mut line)?;
    match line.strip_suffix('\n') {
        Some(line) => Ok(line.trim_end_matches('\r').to_owned()),
        None => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn read_reply(mut from: impl BufRead) -> io::Result<Reply> {
    let status = line(&mut from)?
        .strip_prefix("HTTP/1.")
        .and_then(|rest| rest.split(' ').nth(1)?.parse().ok())
        .ok_or_else(|| malformed("not an HTTP/1 answer"))?;
    let (mut length, mut chunked) = (None, false);
    loop {
        let header = line(&mut from)?;
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            let value = value.trim().parse::<u64>();
            length = Some(value.map_err(|_| malformed("bad content length"))?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.trim().eq_ignore_ascii_case("chunked");
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let size = line(&mut from)?;
            let size = size.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| malformed("bad chunk"))?;
            if size == 0 {
                break;
            }
            read_exactly(&mut from, size, &mut body)?;
            if !line(&mut from)?.is_empty() {
                return Err(malformed("bad chunk"));
            }
        }
    } else if let Some(length) = length {
        read_exactly(&mut from, length, &mut body)?;
    } else {
        from.read_to_end(&mut body)?;
    }
    let body = std::str::from_utf8(&body)
        .ok()
        .and_then(|text| Json::parse(text).ok())
        .unwrap_or(Json::Null);
    Ok(Reply { status, body })
}

/// Grows with what arrives. A claimed length alone reserves nothing.
fn read_exactly(from: &mut impl BufRead, size: u64, into: &mut Vec<u8>) -> io::Result<()> {
    if from.take(size).read_to_end(into)? as u64 == size {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_addresses_on_this_machine_are_accepted() {
        for url in [
            "http://127.0.0.1:8081",
            "http://127.0.0.1",
            "http://[::1]:9/api/",
        ] {
            assert!(Endpoint::new(url).is_ok(), "{url}");
        }
        for url in [
            "https://127.0.0.1",
            "http://192.0.2.1:80",
            "http://user@127.0.0.1",
            "http://127.0.0.1/\r\nX: y",
            "http://",
        ] {
            assert!(Endpoint::new(url).is_err(), "{url}");
        }
    }

    #[test]
    fn whole_answers_are_read_and_cut_ones_are_lost() {
        let read = |text: &str| read_reply(text.as_bytes());
        for whole in [
            "HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\n{\"a\":1}",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x\r\n\":1}\r\n0\r\n\r\n",
            "HTTP/1.0 200 OK\r\n\r\n{\"a\":1}",
        ] {
            let reply = read(whole).unwrap();
            assert!(reply.is_success());
            assert_eq!(reply.body.get("a").as_i64(), Some(1), "{whole}");
        }
        for cut in [
            "",
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"a\"",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n",
        ] {
            assert!(read(cut).is_err(), "{cut}");
        }
    }
}
