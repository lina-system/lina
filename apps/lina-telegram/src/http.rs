// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! JSON calls to a service. An `https://` address may be anywhere. `http://` has no TLS, so it is refused outside
//! this machine.

use crate::json::Json;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CONNECT: Duration = Duration::from_secs(5);
const HANDSHAKE: Duration = Duration::from_secs(10);
/// 100 updates of the longest messages stay well below this.
const MAX_REPLY: u64 = 16 * 1024 * 1024;

/// Has no `Debug`, and its errors leave out the path, because the path can hold the bot token.
#[derive(Clone)]
pub struct Endpoint {
    reach: Reach,
    host: String,
    path: String,
    headers: String,
}

#[derive(Clone)]
enum Reach {
    /// Looked up once, so that a name cannot lead off this machine later.
    Local(Vec<SocketAddr>),
    /// `target` is looked up for each connection, so the bridge can start offline and follow a changed address.
    Secure {
        target: String,
        name: ServerName<'static>,
        config: Arc<ClientConfig>,
    },
}

#[derive(Debug)]
pub enum CallError {
    /// No part of the request left, so the service cannot have acted on the call.
    NotSent(io::Error),
    /// The request began to leave and no whole answer came back. The service may have acted on it.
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
        let (rest, secure) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
            (Some(rest), _) => (rest, true),
            (_, Some(rest)) => (rest, false),
            _ => return Err("address must start with https:// or http://".into()),
        };
        if rest.contains(|c: char| c.is_whitespace() || c.is_control() || "@?#".contains(c)) {
            return Err("address may hold only a host, a port and a path".into());
        }
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let port = host
            .rsplit_once(':')
            .filter(|(_, port)| port.parse::<u16>().is_ok());
        let target = match port {
            Some(_) => host.to_owned(),
            None => format!("{host}:{}", if secure { 443 } else { 80 }),
        };
        let reach = if secure {
            let name = port.map_or(host, |(name, _)| name);
            let address = name.strip_prefix('[').and_then(|n| n.strip_suffix(']'));
            Reach::Secure {
                target,
                name: ServerName::try_from(address.unwrap_or(name).to_owned())
                    .map_err(|_| format!("{host} is not a host name"))?,
                config: trusting(webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect()),
            }
        } else {
            let addresses: Vec<_> = target
                .to_socket_addrs()
                .map_err(|error| format!("cannot resolve {host}: {error}"))?
                .collect();
            if addresses.is_empty() || !addresses.iter().all(|address| address.ip().is_loopback()) {
                return Err(format!("{host} is not on this machine"));
            }
            Reach::Local(addresses)
        };
        Ok(Self {
            reach,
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
        match &self.reach {
            Reach::Local(addresses) => {
                let stream = connect(addresses, Ok).map_err(CallError::NotSent)?;
                let until = Instant::now() + limit;
                self.exchange(Until { stream, until }, method, route, body)
            }
            Reach::Secure {
                target,
                name,
                config,
            } => {
                let mut stream = target
                    .to_socket_addrs()
                    .and_then(|found| {
                        connect(&found.collect::<Vec<_>>(), |stream| {
                            shake_hands(stream, name, config)
                        })
                    })
                    .map_err(CallError::NotSent)?;
                stream.sock.until = Instant::now() + limit;
                self.exchange(stream, method, route, body)
            }
        }
        .map_err(CallError::Lost)
    }

    fn exchange(
        &self,
        mut stream: impl Read + Write,
        method: &str,
        route: &str,
        body: &str,
    ) -> io::Result<Reply> {
        let request = format!(
            "{method} {}/{route} HTTP/1.1\r\nHost: {}\r\n{}Content-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.path,
            self.host,
            self.headers,
            body.len(),
        );
        stream.write_all(request.as_bytes())?;
        // TLS reports a failed write only here.
        stream.flush()?;
        read_reply(BufReader::new(stream.take(MAX_REPLY)))
    }
}

fn trusting(roots: RootCertStore) -> Arc<ClientConfig> {
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .expect("the provider supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
}

/// The first address on which `open` succeeds too.
fn connect<S>(
    addresses: &[SocketAddr],
    open: impl Fn(TcpStream) -> io::Result<S>,
) -> io::Result<S> {
    let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for address in addresses {
        match TcpStream::connect_timeout(address, CONNECT).and_then(&open) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Checks the certificate before any of the request, which holds the bot token, is written.
fn shake_hands(
    stream: TcpStream,
    name: &ServerName<'static>,
    config: &Arc<ClientConfig>,
) -> io::Result<StreamOwned<ClientConnection, Until>> {
    let mut tls = ClientConnection::new(config.clone(), name.clone()).map_err(io::Error::other)?;
    let until = Instant::now() + HANDSHAKE;
    let mut stream = Until { stream, until };
    while tls.is_handshaking() {
        tls.complete_io(&mut stream)?;
    }
    Ok(StreamOwned::new(tls, stream))
}

/// Bounds all reads and writes together. A socket timeout alone starts over with each byte.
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

impl Write for Until {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(left(self.until)?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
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
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection};
    use std::net::TcpListener;
    use std::thread;

    const LIMIT: Duration = Duration::from_secs(10);
    // For `localhost` only, signed by `ca.der`. tests/tls/README.md tells how they were made.
    const CA: &[u8] = include_bytes!("../tests/tls/ca.der");
    const CERTIFICATE: &[u8] = include_bytes!("../tests/tls/localhost.der");
    const KEY: &[u8] = include_bytes!("../tests/tls/localhost.key.der");

    /// Gives each connection to `handle` and answers with the port.
    fn listen(handle: impl Fn(TcpStream) + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            listener
                .incoming()
                .for_each(|stream| handle(stream.unwrap()))
        });
        port
    }

    /// Reads one request over TLS, then sends `answer` and hangs up.
    fn listen_tls(answer: &'static str) -> u16 {
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CERTIFICATE)],
                PrivatePkcs8KeyDer::from(KEY).into(),
            )
            .unwrap();
        let config = Arc::new(config);
        listen(move |stream| {
            let tls = ServerConnection::new(config.clone()).unwrap();
            let mut stream = BufReader::new(StreamOwned::new(tls, stream));
            // A client that refuses the certificate ends this early.
            while line(&mut stream).is_ok_and(|line| !line.is_empty()) {}
            let _ = stream.get_mut().write_all(answer.as_bytes());
        })
    }

    fn get(host: &str, port: u16, trust_test_ca: bool) -> Result<Reply, CallError> {
        let mut endpoint = Endpoint::new(&format!("https://{host}:{port}")).unwrap();
        if trust_test_ca && let Reach::Secure { config, .. } = &mut endpoint.reach {
            let mut roots = RootCertStore::empty();
            roots.add(CertificateDer::from(CA)).unwrap();
            *config = trusting(roots);
        }
        endpoint.get("getMe", LIMIT)
    }

    #[test]
    fn a_trusted_server_answers_over_tls() {
        let port = listen_tls("HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"a\":1}");
        let reply = get("localhost", port, true).unwrap();
        assert!(reply.is_success());
        assert_eq!(reply.body.get("a").as_i64(), Some(1));
    }

    #[test]
    fn a_call_is_not_sent_without_a_verified_connection() {
        let port = listen_tls("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        let hangs_up = listen(|mut stream| {
            let _ = stream.read(&mut [0; 16]);
        });
        for (what, result, reason) in [
            (
                "another name",
                get("127.0.0.1", port, true),
                "NotValidForName",
            ),
            (
                "unknown issuer",
                get("localhost", port, false),
                "UnknownIssuer",
            ),
            ("cut handshake", get("localhost", hangs_up, true), ""),
            // Accepted at the start and looked up only here.
            ("no such host", get("bot-api.invalid", 443, true), ""),
        ] {
            let Err(CallError::NotSent(error)) = result else {
                panic!("{what}: {result:?}");
            };
            assert!(format!("{error:?}").contains(reason), "{what}: {error:?}");
        }
    }

    #[test]
    fn a_call_is_lost_when_the_connection_ends_after_the_request_began() {
        for cut in [
            "",
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"a\"",
            "HTTP/1.1 200 OK\r\n\r\n{",
        ] {
            let result = get("localhost", listen_tls(cut), true);
            assert!(
                matches!(result, Err(CallError::Lost(_))),
                "{cut}: {result:?}"
            );
        }
    }

    #[test]
    fn plain_addresses_must_be_on_this_machine_and_tls_ones_may_be_anywhere() {
        for url in [
            "http://127.0.0.1:8081",
            "http://127.0.0.1",
            "http://[::1]:9/api/",
            "https://api.telegram.org",
            "https://192.0.2.1:8443/api",
            "https://[2001:db8::1]:8443",
        ] {
            assert!(Endpoint::new(url).is_ok(), "{url}");
        }
        for url in [
            "http://192.0.2.1:80",
            "ftp://127.0.0.1",
            "https://user@api.telegram.org",
            "https://api.telegram.org:99999",
            "https://",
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
