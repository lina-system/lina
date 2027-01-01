// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The one mail account, beside the runtime of the real core as of the demo.

use std::path::PathBuf;

use lina_api::backend::{
    AccountId, Accounts, ApprovedSend, Ask, Controller, Evidence, Fault, FaultKind, Finding,
    Finished, Reply, ReplyLog, Research, RuntimeBackend, SearchQuery, Stop, Uuid, WebPage,
};
use lina_mail::MailAccount;
use lina_psyche_bridge::PsycheRuntime;

pub struct Mailbox(pub Option<MailAccount>);

impl Mailbox {
    /// The account, if it is the one that is named.
    pub fn of(&self, account: &AccountId) -> Option<&MailAccount> {
        self.0.as_ref().filter(|mail| mail.id() == account)
    }

    /// Without the account nobody can tell, and the owner is asked.
    pub fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.of(&send.act.account)
            .map_or(Ok(Finding::Inconclusive), |mail| mail.find(send))
    }
}

/// Psyche decides and writes, and an approved mail goes out from the account.
pub struct Agent {
    pub psyche: PsycheRuntime,
    pub mail: Mailbox,
}

impl Accounts for Agent {
    fn controller(&self, account: &AccountId) -> Option<Controller> {
        self.mail.of(account).map(|_| Controller::Owner)
    }
}

impl RuntimeBackend for Agent {
    fn start(&self) -> Result<(), Fault> {
        self.psyche.start()
    }

    fn recover(&self, request: Uuid) -> Result<Option<Reply>, Fault> {
        self.psyche.recover(request)
    }

    fn search(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault> {
        self.psyche.search(ask, stop)
    }

    fn is_about(&self, running: &Ask, message: &str, stop: &Stop) -> Result<bool, Fault> {
        self.psyche.is_about(running, message, stop)
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        self.psyche.reply(ask, log, stop)
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        let Some(mail) = self.mail.of(&send.act.account) else {
            return Err(Fault::new(
                FaultKind::Refused,
                "the account of this send is not connected",
            ));
        };
        mail.send(send)
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.mail.find(send)
    }

    fn verify(&self, work: &Finished, stop: &Stop) -> Result<Evidence, Fault> {
        self.psyche.verify(work, stop)
    }

    fn judge(&self, work: &Finished, stop: &Stop) -> Result<bool, Fault> {
        self.psyche.judge(work, stop)
    }

    fn pages(&self, research: &Research) -> Result<Vec<WebPage>, Fault> {
        self.psyche.pages(research)
    }

    fn work_folder(&self) -> Option<PathBuf> {
        self.psyche.work_folder()
    }
}
