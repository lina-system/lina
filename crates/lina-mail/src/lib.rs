// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Sends an approved mail from one account and compares it with the account's folder of sent mail.
//!
//! A mail in that folder shows that the provider stored it as sent. It does not show that it
//! reached the recipient: a bounce can still come back later.

mod account;
mod content;
mod sent;
mod smtp;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::time::Duration;

use lina_api::backend::{AccountId, ApprovedSend, Fault, FaultKind, Finding};

pub use account::MailAccount;

/// How long each part may take as a whole.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Until the server is ready for the content: connecting, signing in and naming the recipients.
    pub prepare: Duration,
    /// Sending the content and waiting for the answer to it.
    pub transfer: Duration,
    /// One lookup in the folder of sent mail.
    pub lookup: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            prepare: Duration::from_secs(30),
            transfer: Duration::from_secs(120),
            lookup: Duration::from_secs(60),
        }
    }
}

impl MailAccount {
    /// The account that an act must name, which is the address the mail comes from.
    pub fn id(&self) -> &AccountId {
        &self.id
    }

    /// What no text that leaves the core may show, for `lina_api::Secrets`.
    pub fn secrets(&self) -> Vec<String> {
        let shown = &self.password;
        // Providers show app passwords in groups and take them without the spaces too.
        let joined: String = shown.split_whitespace().collect();
        vec![shown.clone(), joined]
    }

    /// For `RuntimeBackend::send`. Sends once. It returns the `Message-ID` only when the mail is in
    /// the folder of sent mail as approved. Any error but `OutcomeUnknown` promises that nothing
    /// went out.
    pub fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        let mail = content::write(self, send)?;
        block_on(smtp::deliver(self, &mail))?;
        match self.find(send) {
            Ok(Finding::Accepted) => Ok(send.message_id()),
            _ => Err(Fault::new(
                FaultKind::OutcomeUnknown,
                "the mail server took the mail, but it is not confirmed in the folder of sent mail",
            )),
        }
    }

    /// For `RuntimeBackend::find`. Reads the folder of sent mail and changes nothing in it.
    ///
    /// It never returns `NotAccepted`: a provider can store a sent mail late or not at all, so a
    /// missing one does not show that nothing went out.
    pub fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        if send.act.account != self.id {
            return Ok(Finding::Inconclusive);
        }
        let found = block_on(async {
            tokio::time::timeout(self.limits.lookup, sent::records(self, send))
                .await
                .unwrap_or_else(|_| Err(transient("the lookup in the sent mail took too long")))
        })?;
        Ok(match &found[..] {
            [record] => send.compare(record),
            _ => Finding::Inconclusive,
        })
    }
}

fn transient(message: &str) -> Fault {
    Fault::new(FaultKind::Transient, message)
}

fn refused(message: impl Into<String>) -> Fault {
    Fault::new(FaultKind::Refused, message)
}

/// The core calls from threads of its own, one call at a time.
fn block_on<T>(work: impl Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| transient("cannot start a connection"))?;
    let result = runtime.block_on(work);
    // A name lookup that hangs must not hold the call past its limit.
    runtime.shutdown_background();
    result
}
