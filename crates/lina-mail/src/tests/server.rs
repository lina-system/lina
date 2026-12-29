// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A mail provider on this machine: SMTP that takes mails and IMAP with one folder of sent mail.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use crate::account::Encryption;

pub const CA: &[u8] = include_bytes!("tls/ca.der");
pub const PASSWORD: &str = "abcd \"efgh\" ijkl";

/// What the SMTP server does with a mail whose content it was sent.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum After {
    #[default]
    Accept,
    /// It takes the mail and hangs up without an answer.
    HangUp,
    /// It takes the mail and never answers.
    Silence,
    /// It refuses the mail with this answer.
    Refuse(&'static str),
}

#[derive(Default)]
pub struct State {
    pub after: After,
    /// The command that gets the answer instead of the usual one, such as `RCPT`.
    pub answer: Option<(&'static str, &'static str)>,
    /// The provider stores no copy of a sent mail by itself.
    pub stores_nothing: bool,
    /// Changes a mail before it is stored as sent.
    pub change: Option<fn(String) -> String>,
    /// Mails the server took responsibility for.
    pub received: Vec<Vec<u8>>,
    pub recipients: Vec<String>,
    pub sent: Vec<Vec<u8>>,
    pub imap_commands: Vec<String>,
    /// The first line of each SMTP connection after its TLS, if any.
    pub sign_ins: usize,
}

#[derive(Clone)]
pub struct Provider {
    pub state: Arc<Mutex<State>>,
    pub smtp: u16,
    pub imap: u16,
}

impl Provider {
    pub fn start(tls: Encryption) -> Self {
        let state = Arc::<Mutex<State>>::default();
        let smtp = listen(tls, state.clone(), serve_smtp);
        let imap = listen(tls, state.clone(), serve_imap);
        Self { state, smtp, imap }
    }

    pub fn with<T>(&self, act: impl FnOnce(&mut State) -> T) -> T {
        act(&mut self.state.lock().unwrap())
    }
}

type Serve = fn(&mut Wire, Encryption, &Mutex<State>) -> io::Result<()>;

fn listen(tls: Encryption, state: Arc<Mutex<State>>, serve: Serve) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let state = state.clone();
            thread::spawn(move || {
                let mut wire = Wire::Plain(BufReader::new(stream.unwrap()));
                if tls == Encryption::Implicit {
                    wire = wire.encrypted();
                }
                // A client that hangs up ends this early.
                let _ = serve(&mut wire, tls, &state);
            });
        }
    });
    port
}

enum Wire {
    Plain(BufReader<TcpStream>),
    Secure(Box<BufReader<StreamOwned<ServerConnection, TcpStream>>>),
    Closed,
}

impl Wire {
    fn encrypted(self) -> Self {
        let Self::Plain(stream) = self else {
            panic!("only a plain connection can be encrypted");
        };
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(
                    include_bytes!("tls/localhost.der").as_slice(),
                )],
                PrivatePkcs8KeyDer::from(include_bytes!("tls/localhost.key.der").as_slice()).into(),
            )
            .unwrap();
        let tls = ServerConnection::new(Arc::new(config)).unwrap();
        let stream = StreamOwned::new(tls, stream.into_inner());
        Self::Secure(Box::new(BufReader::new(stream)))
    }

    fn encrypt(&mut self) {
        *self = std::mem::replace(self, Self::Closed).encrypted();
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = vec![];
        let read = match self {
            Self::Plain(stream) => stream.read_until(b'\n', &mut line)?,
            Self::Secure(stream) => stream.read_until(b'\n', &mut line)?,
            Self::Closed => 0,
        };
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(String::from_utf8(line).unwrap())
    }

    fn say(&mut self, bytes: impl AsRef<[u8]>) -> io::Result<()> {
        fn all(stream: &mut (impl Read + Write), bytes: &[u8]) -> io::Result<()> {
            stream.write_all(bytes)?;
            stream.flush()
        }
        match self {
            Self::Plain(stream) => all(stream.get_mut(), bytes.as_ref()),
            Self::Secure(stream) => all(stream.get_mut(), bytes.as_ref()),
            Self::Closed => Ok(()),
        }
    }
}

fn serve_smtp(wire: &mut Wire, tls: Encryption, state: &Mutex<State>) -> io::Result<()> {
    wire.say("220 test\r\n")?;
    let mut secure = tls != Encryption::StartTls;
    loop {
        let line = wire.line()?;
        let command = line.split([' ', '\r']).next().unwrap().to_owned();
        let answer = state.lock().unwrap().answer;
        if let Some((at, answer)) = answer
            && at == command
        {
            if answer.is_empty() {
                return Ok(());
            }
            wire.say(answer)?;
            continue;
        }
        match command.as_str() {
            "EHLO" if secure => wire.say("250-test\r\n250 AUTH PLAIN LOGIN\r\n")?,
            "EHLO" => wire.say("250-test\r\n250 STARTTLS\r\n")?,
            "STARTTLS" => {
                wire.say("220 go\r\n")?;
                wire.encrypt();
                secure = true;
            }
            "AUTH" => {
                assert!(secure, "the password came in plain text");
                state.lock().unwrap().sign_ins += 1;
                wire.say("235 ok\r\n")?;
            }
            "MAIL" => wire.say("250 ok\r\n")?,
            "RCPT" => {
                state.lock().unwrap().recipients.push(line.trim().into());
                wire.say("250 ok\r\n")?;
            }
            "DATA" => {
                wire.say("354 go\r\n")?;
                let mut mail = String::new();
                loop {
                    let line = wire.line()?;
                    if line == ".\r\n" {
                        break;
                    }
                    mail.push_str(line.strip_prefix('.').unwrap_or(&line));
                }
                let after = {
                    let mut state = state.lock().unwrap();
                    if !matches!(state.after, After::Refuse(_)) {
                        state.received.push(mail.clone().into_bytes());
                        if !state.stores_nothing {
                            let stored = state.change.map_or(mail.clone(), |change| change(mail));
                            state.sent.push(stored.into_bytes());
                        }
                    }
                    state.after
                };
                match after {
                    After::Accept => wire.say("250 taken\r\n")?,
                    After::HangUp => return Ok(()),
                    After::Silence => thread::sleep(Duration::from_secs(5)),
                    After::Refuse(answer) => wire.say(answer)?,
                }
            }
            _ => wire.say("250 ok\r\n")?,
        }
    }
}

fn serve_imap(wire: &mut Wire, tls: Encryption, state: &Mutex<State>) -> io::Result<()> {
    wire.say("* OK test\r\n")?;
    let mut secure = tls != Encryption::StartTls;
    loop {
        let line = wire.line()?;
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        state.lock().unwrap().imap_commands.push(command.into());
        let mut answer = vec![];
        let mut done = "OK done";
        if command == "STARTTLS" {
            wire.say(format!("{tag} OK go\r\n"))?;
            wire.encrypt();
            secure = true;
            continue;
        } else if let Some(names) = command.strip_prefix("LOGIN ") {
            assert!(secure, "the password came in plain text");
            let password = PASSWORD.replace('"', "\\\"");
            if names != format!("\"owner\" \"{password}\"") {
                // Some servers repeat what they do not understand.
                wire.say(format!("{tag} NO cannot sign in with {names}\r\n"))?;
                continue;
            }
        } else if command == "LIST \"\" *" {
            answer.extend(
                b"* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                * LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Mail\"\r\n",
            );
        } else if command == "EXAMINE \"Sent Mail\"" || command == "EXAMINE \"Other\"" {
            answer.extend(b"* 0 EXISTS\r\n");
            done = "OK [READ-ONLY] done";
        } else if let Some(wanted) = command.strip_prefix("UID SEARCH HEADER Message-ID ") {
            // As the standard says: the header contains the text, in any case.
            let wanted = wanted.trim_matches('"').to_lowercase();
            answer.extend(b"* SEARCH");
            for (i, mail) in state.lock().unwrap().sent.iter().enumerate() {
                let head = String::from_utf8_lossy(mail).to_lowercase();
                let head = head.replace("\r\n ", " ");
                let id = head.lines().find(|line| line.starts_with("message-id:"));
                if id.is_some_and(|id| id.contains(&wanted)) {
                    answer.extend(format!(" {}", i + 1).bytes());
                }
            }
            answer.extend(b"\r\n");
        } else if let Some(uid) = command
            .strip_prefix("UID FETCH ")
            .and_then(|rest| rest.strip_suffix(" (UID BODY.PEEK[])"))
        {
            let mail = &state.lock().unwrap().sent[uid.parse::<usize>().unwrap() - 1];
            let head = format!("* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n", mail.len());
            answer.extend(head.bytes());
            answer.extend(mail);
            answer.extend(b")\r\n");
        } else if command != "LOGOUT" {
            // Everything else, above all SELECT, could change the folder.
            done = "BAD not here";
        }
        answer.extend(format!("{tag} {done}\r\n").bytes());
        wire.say(answer)?;
    }
}
