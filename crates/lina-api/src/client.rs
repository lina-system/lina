// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A blocking client of the app API for a terminal and for tests.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::http::{encode, read_head};
use crate::json::Json;
use crate::ws::{self, Frame};

const CONNECT: Duration = Duration::from_secs(5);
/// Longer than the server is silent on an open event stream.
const SILENCE: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Client {
    /// `localhost` can name both loopback families while the server has one.
    addrs: Vec<SocketAddr>,
    token: String,
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    /// `Null` for an empty body.
    pub body: Json,
}

impl Response {
    pub fn code(&self) -> Option<&str> {
        self.body.text_at(&["error", "code"])
    }
}

pub enum Sent {
    /// The reply stream ended after its `done` event.
    Streamed,
    Refused(Response),
}

type Opened = (u16, Vec<(String, String)>, BufReader<TcpStream>);

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Client {
    /// `server` is `http://` and a loopback address, because the token travels in plain text.
    pub fn new(server: &str, token: &str) -> io::Result<Self> {
        let host = server
            .strip_prefix("http://")
            .map(|rest| rest.strip_suffix('/').unwrap_or(rest))
            .ok_or_else(|| invalid("the server address starts with http://"))?;
        let addrs: Vec<_> = host
            .to_socket_addrs()?
            .filter(|addr| addr.ip().is_loopback())
            .collect();
        if addrs.is_empty() {
            return Err(invalid("only a server on this machine is supported"));
        }
        if token.is_empty() || token.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(invalid("the token is not usable"));
        }
        Ok(Self {
            addrs,
            token: token.to_owned(),
        })
    }

    fn connect(&self) -> io::Result<TcpStream> {
        let mut result = Err(invalid("the server has no address"));
        for addr in &self.addrs {
            result = TcpStream::connect_timeout(addr, CONNECT);
            if result.is_ok() {
                break;
            }
        }
        result
    }

    fn open(
        &self,
        method: &str,
        path: &str,
        extra: &str,
        body: Option<&Json>,
        read_limit: Option<Duration>,
    ) -> io::Result<Opened> {
        let mut stream = self.connect()?;
        let host = stream.peer_addr()?;
        stream.set_read_timeout(read_limit)?;
        stream.set_write_timeout(Some(CONNECT))?;
        let body = body.map(Json::to_string).unwrap_or_default();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nX-Lina-Token: {}\r\nX-Lina-Client: terminal\r\nContent-Length: {}\r\n{extra}\r\n{body}",
            host,
            self.token,
            body.len()
        )?;
        let mut reader = BufReader::new(stream);
        let (line, headers) = read_head(&mut reader)?;
        let status = line
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or_else(|| invalid("a broken response"))?;
        Ok((status, headers, reader))
    }

    fn rest(status: u16, mut reader: BufReader<TcpStream>) -> io::Result<Response> {
        let mut text = String::new();
        reader.read_to_string(&mut text)?;
        let body = if text.is_empty() {
            Json::Null
        } else {
            Json::parse(&text).ok_or_else(|| invalid("a broken response body"))?
        };
        Ok(Response { status, body })
    }

    /// Without a read limit: an approval answers only after its send has ended.
    pub fn call(&self, method: &str, path: &str, body: Option<&Json>) -> io::Result<Response> {
        let (status, _, reader) = self.open(method, path, "", body, None)?;
        Self::rest(status, reader)
    }

    /// Sends a message, or a correction of the message `corrects`, and hands over
    /// each event of the reply. After an error, send the same id again.
    pub fn talk(
        &self,
        agent: &str,
        id: &str,
        text: &str,
        corrects: Option<&str>,
        mut each: impl FnMut(&str, &Json),
    ) -> io::Result<Sent> {
        let mut path = format!("/api/lina/agents/{}/talk", encode(agent));
        if let Some(message) = corrects {
            path = format!("{path}/messages/{}/correct", encode(message));
        }
        let part = Json::object([("type", "text".into()), ("text", text.into())]);
        let body = Json::object([("id", id.into()), ("parts", vec![part].into())]);
        let (status, _, mut reader) = self.open("POST", &path, "", Some(&body), None)?;
        if status != 200 {
            return Self::rest(status, reader).map(Sent::Refused);
        }
        let mut event = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let line = line.trim_end();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.to_owned();
            } else if let Some(data) = line.strip_prefix("data: ") {
                let data = Json::parse(data).ok_or_else(|| invalid("a broken event"))?;
                each(&event, &data);
                if event == "done" {
                    return Ok(Sent::Streamed);
                }
            }
        }
    }

    pub fn history(&self, agent: &str) -> io::Result<Response> {
        let path = format!("/api/lina/agents/{}/talk", encode(agent));
        self.call("GET", &path, None)
    }

    /// `message` keeps a late stop from ending a newer reply.
    pub fn stop(&self, agent: &str, message: &str) -> io::Result<Response> {
        let path = format!(
            "/api/lina/agents/{}/talk/stop?message_id={}",
            encode(agent),
            encode(message)
        );
        self.call("POST", &path, None)
    }

    pub fn items(&self, query: &str) -> io::Result<Response> {
        self.call("GET", &format!("/api/lina/goals/items?{query}"), None)
    }

    pub fn answer(&self, item: &str, option: &str, target: &str) -> io::Result<Response> {
        let path = format!("/api/lina/goals/items/{}/answer", encode(item));
        let body = Json::object([("option", option.into()), ("target", target.into())]);
        self.call("POST", &path, Some(&body))
    }

    /// Opens the change stream with a one-use ticket, after `since` when given.
    pub fn events(&self, since: Option<&str>) -> io::Result<Events> {
        let issued = self.call("POST", "/api/lina/events/ticket", None)?;
        let ticket = issued
            .body
            .text_at(&["ticket"])
            .ok_or_else(|| invalid("the server gave no ticket"))?;
        let mut path = format!("/api/lina/events?ticket={}", encode(ticket));
        if let Some(since) = since {
            path.push_str(&format!("&since={}", encode(since)));
        }
        let key = ws::new_key()?;
        let upgrade = format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n"
        );
        let (status, headers, reader) = self.open("GET", &path, &upgrade, None, Some(SILENCE))?;
        let accepted = headers
            .iter()
            .any(|(name, value)| name == "sec-websocket-accept" && *value == ws::accept_key(&key));
        if status != 101 || !accepted {
            return Err(invalid("the server did not open the event stream"));
        }
        Ok(Events(reader))
    }
}

/// `ChangeMessage`s as they come. A batch without events only shows that the
/// stream lives.
pub struct Events(BufReader<TcpStream>);

impl Iterator for Events {
    type Item = io::Result<Json>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match ws::read(&mut self.0, false) {
                Ok(Frame::Text(text)) => {
                    return Some(Json::parse(&text).ok_or_else(|| invalid("a broken change")));
                }
                Ok(Frame::Ping(data)) => {
                    if let Err(error) = ws::pong(self.0.get_mut(), &data, true) {
                        return Some(Err(error));
                    }
                }
                Ok(Frame::Pong) => {}
                Ok(Frame::Close) => return None,
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn an_address_that_refuses_leads_to_the_next_one() {
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = server.local_addr().unwrap();
        let client = Client {
            addrs: vec![closed, open],
            token: "token".into(),
        };
        assert_eq!(client.connect().unwrap().peer_addr().unwrap(), open);
    }
}
