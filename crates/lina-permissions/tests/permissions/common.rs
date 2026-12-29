// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One project with a guide to send, and a stand-in for the providers of the accounts.

use lina_permissions::sdk::*;

/// `owner@` is the owner's account, `lina@` and `nova@` belong to those agents, and nobody
/// confirms any other.
pub struct Provider;

impl Accounts for Provider {
    fn controller(&self, account: &AccountId) -> Option<Controller> {
        match account.as_str() {
            "owner@" => Some(Controller::Owner),
            "lina@" => Some(Controller::Agent(agent("lina"))),
            "nova@" => Some(Controller::Agent(agent("nova"))),
            _ => None,
        }
    }
}

pub fn agent(id: &str) -> AgentId {
    AgentId::new(id).unwrap()
}

pub fn recipients(ids: &[&str]) -> std::collections::BTreeSet<RecipientId> {
    ids.iter()
        .map(|id| RecipientId::new(*id).unwrap())
        .collect()
}

pub fn project(id: &str) -> ProjectId {
    ProjectId::new(id).unwrap()
}

/// The final guide of the fair, from Lina's own account to the team.
pub fn guide() -> OutwardAct {
    OutwardAct {
        kind: ActKind::Send,
        task: TaskId::new("send-guide").unwrap(),
        agent: agent("lina"),
        voice: Voice::Agent,
        account: AccountId::new("lina@").unwrap(),
        target: TargetId::new("mail").unwrap(),
        recipients: recipients(&["team"]),
        subject: "The guide".into(),
        body: ContentDigest([1; 32]),
        attachments: vec![Attachment {
            name: "guide.pdf".into(),
            mime: "application/pdf".into(),
            digest: ContentDigest([2; 32]),
        }],
        material: Some(Material {
            project: project("fair"),
            class: MaterialClass::new("guide").unwrap(),
            is_final: true,
        }),
    }
}

/// The same guide in the owner's name.
pub fn owner_mail() -> OutwardAct {
    OutwardAct {
        voice: Voice::Owner,
        account: AccountId::new("owner@").unwrap(),
        ..guide()
    }
}

pub fn scope() -> Scope {
    Scope {
        agent: agent("lina"),
        account: AccountId::new("lina@").unwrap(),
        project: project("fair"),
        recipients: recipients(&["team", "printer"]),
        class: MaterialClass::new("guide").unwrap(),
    }
}

pub fn delegation_id() -> DelegationId {
    DelegationId::new("guides").unwrap()
}

pub fn delegated() -> Outbox {
    let mut outbox = Outbox::default();
    outbox
        .delegate(&Asker::OwnerCard, delegation_id(), scope())
        .unwrap();
    outbox
}

pub fn approve(outbox: &mut Outbox, id: &str, act: &OutwardAct) -> ApprovalId {
    let id = ApprovalId::new(id).unwrap();
    outbox
        .approve(&Asker::OwnerCard, id.clone(), act.clone())
        .unwrap();
    id
}

/// Named changes, each to one part of an act.
pub type Change = (&'static str, fn(&mut OutwardAct));
