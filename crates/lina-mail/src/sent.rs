// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Reads the folder of sent mail over IMAP. `EXAMINE` opens it read-only and `BODY.PEEK` leaves
//! the marks of a mail as they are.

use std::fmt;

use async_imap::imap_proto::{NameAttribute, Response, Status};
use async_imap::{Client, Session, error::Error};
use futures_util::TryStreamExt;
use lina_contract::fault::Fault;
use lina_contract::outward::{ApprovedSend, ReceiverRecord};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::account::{Encryption, MailAccount};
use crate::{content, refused, transient};

trait Stream: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug> Stream for T {}

/// The mails whose `Message-ID` is that of `send`. It stops at the second, which already says that
/// the id tells nothing.
pub(crate) async fn records(
    account: &MailAccount,
    send: &ApprovedSend,
) -> Result<Vec<ReceiverRecord>, Fault> {
    let mut session = sign_in(account).await?;
    let folder = match &account.sent_folder {
        Some(name) => name.clone(),
        None => marked_as_sent(&mut session).await?,
    };
    session
        .examine(&folder)
        .await
        .map_err(failed("opening the folder of sent mail"))?;
    let id = send.message_id();
    let found = session
        .uid_search(format!(
            "HEADER Message-ID \"{}\"",
            id.trim_matches(['<', '>'])
        ))
        .await
        .map_err(failed("the search"))?;
    let mut records = vec![];
    for uid in found {
        let mails: Vec<_> = session
            .uid_fetch(uid.to_string(), "(UID BODY.PEEK[])")
            .await
            .map_err(failed("reading a mail"))?
            .try_collect()
            .await
            .map_err(failed("reading a mail"))?;
        let mail = mails
            .iter()
            .find(|mail| mail.uid == Some(uid))
            .and_then(|mail| mail.body())
            // It may be the wanted one, so the others alone tell nothing.
            .ok_or_else(|| transient("the IMAP server did not return a mail it found"))?;
        records.extend(content::read(account, send, mail));
        if records.len() > 1 {
            break;
        }
    }
    // The answer is already there.
    let _ = session.logout().await;
    Ok(records)
}

async fn sign_in(account: &MailAccount) -> Result<Session<Box<dyn Stream>>, Fault> {
    let host = &account.imap;
    let unreachable = |_| transient("cannot connect to the IMAP server");
    let tcp = TcpStream::connect((host.name.as_str(), host.port))
        .await
        .map_err(unreachable)?;
    let client = match host.tls {
        Encryption::Implicit => greeted(encrypt(account, Box::new(tcp)).await?).await?,
        Encryption::None => greeted(Box::new(tcp)).await?,
        Encryption::StartTls => {
            let mut plain = greeted(Box::new(tcp)).await?;
            plain
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(failed("STARTTLS"))?;
            // Whatever the server said early in plain text is dropped with the old client.
            Client::new(encrypt(account, plain.into_inner()).await?)
        }
    };
    client
        .login(&account.username, &account.password)
        .await
        .map_err(|(error, _)| failed("the sign-in")(error))
}

async fn greeted(stream: Box<dyn Stream>) -> Result<Client<Box<dyn Stream>>, Fault> {
    let mut client = Client::new(stream);
    let greeting = client
        .read_response()
        .await
        .map_err(|_| transient("the IMAP server broke off"))?;
    match greeting.as_ref().map(|greeting| greeting.parsed()) {
        Some(Response::Data {
            status: Status::Ok, ..
        }) => Ok(client),
        _ => Err(transient("the IMAP server did not greet")),
    }
}

async fn encrypt(account: &MailAccount, stream: Box<dyn Stream>) -> Result<Box<dyn Stream>, Fault> {
    let name = ServerName::try_from(account.imap.name.clone())
        .map_err(|_| refused("the IMAP host is not a host name"))?;
    let stream = TlsConnector::from(account.tls_config())
        .connect(name, stream)
        .await
        .map_err(|_| transient("no trusted TLS connection to the IMAP server"))?;
    Ok(Box::new(stream))
}

/// The one folder with the mark `\Sent` (RFC 6154). Its name depends on provider and language.
async fn marked_as_sent(session: &mut Session<Box<dyn Stream>>) -> Result<String, Fault> {
    let names: Vec<_> = session
        .list(None, Some("*"))
        .await
        .map_err(failed("listing the folders"))?
        .try_collect()
        .await
        .map_err(failed("listing the folders"))?;
    let mut sent = names
        .iter()
        .filter(|name| name.attributes().contains(&NameAttribute::Sent));
    match (sent.next(), sent.next()) {
        (Some(folder), None) => Ok(folder.name().to_owned()),
        _ => Err(refused(
            "the IMAP server marks no single folder as sent mail, so set `sent_folder`",
        )),
    }
}

/// Leaves out the words of the server, which can repeat what it was sent.
fn failed(step: &'static str) -> impl Fn(Error) -> Fault {
    move |error| match error {
        Error::No(_) | Error::Bad(_) => refused(format!("the IMAP server refused {step}")),
        _ => transient(&format!("the IMAP server broke off at {step}")),
    }
}
