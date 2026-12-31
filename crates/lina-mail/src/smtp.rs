// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Hands a mail to the SMTP server. The steps are separate, because only a failure before the
//! content leaves, or a refusal by the server, shows that nothing went out.

use lettre::transport::smtp::Error;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{
    AsyncSmtpConnection, Certificate, CertificateStore, TlsParameters,
};
use lettre::transport::smtp::commands::{Data, Mail as MailFrom, Rcpt};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::response::Severity;
use lina_contract::fault::{Fault, FaultKind};
use tokio::time::timeout;

use crate::account::{Encryption, MailAccount};
use crate::content::Mail;
use crate::{refused, transient};

pub(crate) async fn deliver(account: &MailAccount, mail: &Mail) -> Result<(), Fault> {
    let mut connection = timeout(account.limits.prepare, prepare(account, mail))
        .await
        .map_err(|_| transient("the mail server took too long, and nothing was sent"))??;
    let sent = timeout(account.limits.transfer, connection.message(&mail.bytes)).await;
    match sent {
        Ok(Ok(answer)) if answer.code().severity == Severity::PositiveCompletion => Ok(()),
        Ok(Err(error)) if error.status().is_some() => Err(not_sent("the content", &error)),
        _ => Err(Fault::new(
            FaultKind::OutcomeUnknown,
            "the mail server did not say whether it took the mail",
        )),
    }
}

/// Everything up to the server's word that it waits for the content.
async fn prepare(account: &MailAccount, mail: &Mail) -> Result<AsyncSmtpConnection, Fault> {
    let host = &account.smtp;
    let name = ClientId::default();
    let tls = || {
        let mut tls = TlsParameters::builder(host.name.clone())
            .certificate_store(CertificateStore::WebpkiRoots);
        if let Some(root) = &account.extra_root {
            tls = tls.add_root_certificate(Certificate::from_der(root.to_vec())?);
        }
        tls.build_rustls()
    };
    let failed = |step: &'static str| move |error: Error| not_sent(step, &error);

    let first = (host.tls == Encryption::Implicit)
        .then(tls)
        .transpose()
        .map_err(failed("the connection"))?;
    let server = (host.name.as_str(), host.port);
    let mut connection = AsyncSmtpConnection::connect_tokio1(server, None, &name, first, None)
        .await
        .map_err(failed("the connection"))?;
    if host.tls == Encryption::StartTls {
        let tls = tls().map_err(failed("the connection"))?;
        connection
            .starttls(tls, &name)
            .await
            .map_err(failed("the connection"))?;
    }
    let credentials = Credentials::new(account.username.clone(), account.password.clone());
    connection
        .auth(&[Mechanism::Plain, Mechanism::Login], &credentials)
        .await
        .map_err(failed("the sign-in"))?;
    let from = MailFrom::new(mail.envelope.from().cloned(), vec![]);
    connection
        .command(from)
        .await
        .map_err(failed("the sender"))?;
    // All or none: the approval covers every recipient.
    for recipient in mail.envelope.to() {
        connection
            .command(Rcpt::new(recipient.clone(), vec![]))
            .await
            .map_err(failed("a recipient"))?;
    }
    let ready = connection
        .command(Data)
        .await
        .map_err(failed("the content"))?;
    if !ready.has_code(354) {
        return Err(refused("the mail server did not ask for the content"));
    }
    Ok(connection)
}

/// Gives the code but not the words of the server, which can repeat what it was sent.
fn not_sent(step: &str, error: &Error) -> Fault {
    match error.status() {
        Some(code) if error.is_permanent() => {
            refused(format!("the mail server refused {step} ({code})"))
        }
        Some(code) => transient(&format!("the mail server refused {step} for now ({code})")),
        None if error.is_tls() => transient(&format!("{step} failed: no trusted TLS connection")),
        None => transient(&format!("{step} failed, and nothing was sent")),
    }
}
