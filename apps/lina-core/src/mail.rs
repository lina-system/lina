// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The one mail account, beside the runtime of the real core as of the demo.

use lina_api::backend::{
    AccountId, Accounts, ApprovedSend, Ask, Controller, Evidence, Fault, FaultKind, Finding,
    Finished, Reply, ReplyLog, RuntimeBackend, SearchQuery, Stop, Uuid,
};
use lina_mail::MailAccount;
use lina_psyche_bridge::PsycheRuntime;

pub struct Mailbox(pub Option<MailAccount>);

impl Mailbox {
    /// The account, if it is the one that is named.
    pub fn of(&self, account: &AccountId) -> Option<&MailAccount> {
        self.0.as_ref().filter(|mail| mail.id() == account)
    }
}

/// Psyche decides and writes, and an approved mail goes out from the account.
pub struct Agent {
    pub psyche: PsycheRuntime,
    pub mail: Mailbox,
}

impl Agent {
    fn mailbox(&self, send: &ApprovedSend) -> Result<&MailAccount, Fault> {
        let named = self.mail.of(&send.act.account);
        named.ok_or_else(|| {
            Fault::new(
                FaultKind::Refused,
                "the account of this send is not connected",
            )
        })
    }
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

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        self.psyche.reply(ask, log, stop)
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        self.mailbox(send)?.send(send)
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        // Without the account nobody can tell, and the owner is asked.
        self.mail
            .of(&send.act.account)
            .map_or(Ok(Finding::Inconclusive), |mail| mail.find(send))
    }

    fn verify(&self, work: &Finished, stop: &Stop) -> Result<Evidence, Fault> {
        self.psyche.verify(work, stop)
    }

    fn judge(&self, work: &Finished, stop: &Stop) -> Result<bool, Fault> {
        self.psyche.judge(work, stop)
    }
}
