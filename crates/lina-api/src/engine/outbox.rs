// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Everything between an approval card and the receipt of its send. The delivery ledger moves to
//! Psyche (LINA 0001), and this module is where its contract joins:
//!
//! - [`Engine::decide`] approves a card once. The attempt is in the journal before the host sends.
//! - [`Core::apply_decided`] opens the attempt. From then on the run of the goal is unknown until
//!   a receipt settles it, so a crash can never lead to a second send.
//! - [`Core::apply_sent`] and [`Core::apply_outcome_answered`] take a receipt, from the send, from
//!   a lookup or from the owner. A settled send takes no other one.
//! - [`Engine::look_up_sends`] and [`Engine::settle_open_sends`] look for a send whose outcome is
//!   unknown.
//!
//! A restored backup takes the journal back, so every attempt is in the [`SendLedger`] too, by its
//! content and by its card. [`Core::next_attempt`] asks it before an approval is written, and
//! [`Core::tell_ledger`] brings it up to what the journal knows.
//!
//! The cards and what they show stay in LINA. The conversation and the goals change a send only
//! through the methods here.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use lina_goals::sdk::{GoalStatus, Outputs, StepState};
use lina_permissions::sdk as permit;

use super::{Core, Engine, Phase, Refusal, SELDOM, guarded, now};
use crate::backend::*;
use crate::digest::{hex, sha256};
use crate::telegram::{Origin, Source};
use crate::{Delivery, Work};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardState {
    Open,
    Rejected,
    /// A correction replaced the request before the owner answered.
    Withdrawn,
    Sending,
    Unknown,
    Sent,
    NotSent,
}

/// How far the core got with a send whose outcome is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    Going,
    /// The owner has the question.
    Asked,
    /// The owner could not confirm it. They are not asked again.
    Unconfirmed,
    /// The receiver has it with other content.
    Altered,
}

pub(crate) struct Card {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    pub(crate) step: StepId,
    pub(crate) act: permit::OutwardAct,
    pub(crate) mail: MailDraft,
    /// The message whose reply asked for the send.
    pub(super) origin: Uuid,
    /// The owner withdrew that message. Only `dispatch` still tells what went out.
    pub(crate) withdrawn: bool,
    dispatch: Option<Dispatch>,
    /// All that the owner reads before they approve: the subject, the files and the body.
    pub(crate) body: String,
    pub(crate) state: CardState,
    pub(crate) lookup: Lookup,
    started_at: u64,
    /// When the owner was asked whether it went out.
    pub(crate) asked_at: Option<u64>,
    /// The owner said that it went out.
    pub(crate) confirmed: bool,
    /// The receiver gave a receipt that is not blank.
    receipt: bool,
    pub(crate) at: u64,
    pub(crate) changed: u64,
    delivery: Option<Delivery>,
    next_seq: u64,
}

/// The owner answered an approval, or the question whether a send went out.
pub(crate) struct Decision {
    /// The approval or the question.
    pub(crate) item: Uuid,
    pub(crate) approved: bool,
    pub(crate) at: u64,
}

/// The account of a card was checked before its approval was written.
struct Checked<'a>(&'a permit::AccountId);

impl permit::Accounts for Checked<'_> {
    fn controller(&self, account: &permit::AccountId) -> Option<permit::Controller> {
        (account == self.0).then_some(permit::Controller::Owner)
    }
}

/// The act as the content of `mail` makes it now.
fn act_of(work: &Work, mail: &MailDraft) -> permit::OutwardAct {
    permit::OutwardAct {
        kind: permit::ActKind::Send,
        task: permit::TaskId::new(work.task()).expect("validated task id"),
        agent: permit::AgentId::new(work.goal.agent()).expect("validated agent id"),
        voice: permit::Voice::Owner,
        account: mail.send.account.clone(),
        target: mail.send.target.clone(),
        recipients: [mail.send.recipient.clone()].into(),
        subject: mail.subject.clone(),
        body: permit::ContentDigest(sha256(mail.send.body.as_bytes())),
        attachments: mail.attachments.iter().map(MailFile::approved).collect(),
        material: None,
    }
}

/// What the journal keeps of a send for good.
fn dispatch_of(goal: Uuid, act: &permit::OutwardAct, attempt: u32) -> Dispatch {
    // The lengths keep two different acts from reading alike.
    fn hash<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> [u8; 32] {
        let mut text = vec![];
        for part in parts {
            text.extend((part.len() as u64).to_be_bytes());
            text.extend(part);
        }
        sha256(&text)
    }
    let goal = goal.bytes();
    let to = hash(act.recipients.iter().map(|one| one.as_str().as_bytes()));
    let files = act.attachments.iter().flat_map(|file| {
        [
            file.name.as_bytes(),
            file.mime.as_bytes(),
            &file.digest.0[..],
        ]
    });
    let files = hash(files);
    Dispatch {
        act: hash([
            &goal[..],
            act.account.as_str().as_bytes(),
            act.target.as_str().as_bytes(),
            &to,
            act.subject.as_bytes(),
            &act.body.0,
            &files,
        ]),
        receiver: hash([&goal[..], act.target.as_str().as_bytes(), &to]),
        attempt,
    }
}

/// The result of a send that the ledger says arrived.
fn arrived(proven: bool) -> SendResult {
    let receipt = if proven { "in the ledger of sends" } else { "" };
    SendResult::Accepted(receipt.into())
}

/// A plain message shows only its body.
fn shown(mail: &MailDraft, act: &permit::OutwardAct) -> String {
    let mut head = String::new();
    if !mail.subject.is_empty() {
        head.push_str(&format!("Subject: {}\n", mail.subject));
    }
    for (file, approved) in mail.attachments.iter().zip(&act.attachments) {
        head.push_str(&format!(
            "Attachment: {} ({}, {} bytes, SHA-256 {})\n",
            file.name,
            file.mime,
            file.bytes.len(),
            hex(&approved.digest.0)
        ));
    }
    if !head.is_empty() {
        head.push('\n');
    }
    head + &mail.send.body
}

impl Card {
    /// The item that asks the owner whether an unknown send went out. It has its own id, so
    /// a late press on the approval cannot answer it.
    pub(crate) fn question(&self) -> Uuid {
        Uuid::derived("outcome", self.id, 0)
    }

    /// The report that something else arrived than what the owner approved.
    pub(crate) fn altered(&self) -> Uuid {
        Uuid::derived("altered", self.id, 0)
    }

    pub(crate) fn target(&self) -> String {
        if self.withdrawn {
            return "a receiver that you withdrew".into();
        }
        let recipients: Vec<_> = self
            .act
            .recipients
            .iter()
            .map(ToString::to_string)
            .collect();
        format!("{}: {}", self.act.target, recipients.join(", "))
    }
}

impl Core {
    /// A send gets a card when its step is ready, and a new one after an attempt
    /// that did not go out. A rejected step gets none.
    pub(crate) fn offer_cards(&mut self, goal: usize, at: u64) {
        let row = &self.goals[goal];
        if row.held || row.work.goal.status() != GoalStatus::Open {
            return;
        }
        let mut offered = vec![];
        for mail in &row.sends {
            let draft = &mail.send;
            let earlier = self
                .cards
                .iter()
                .filter(|card| card.goal == goal && card.step == draft.step);
            let latest = earlier.clone().next_back().map(|card| &card.state);
            if !matches!(row.work.goal.state(draft.step), StepState::Queued(_))
                || !matches!(latest, None | Some(CardState::NotSent))
            {
                continue;
            }
            let attempt = earlier.count() as u64;
            let id = Uuid::derived(&format!("card/{}", draft.step), row.id, attempt);
            let mut act = act_of(&row.work, mail);
            if row.withdrawn {
                // The contents that told the sends apart are gone. Alike, they would block each other.
                let receiver = format!("{WITHDRAWN} {id}");
                act.recipients = [permit::RecipientId::new(receiver).expect("valid id")].into();
            }
            self.cards.push(Card {
                id,
                goal,
                step: draft.step,
                body: shown(mail, &act),
                act,
                mail: mail.clone(),
                origin: row.origin,
                withdrawn: row.withdrawn,
                dispatch: None,
                state: CardState::Open,
                lookup: Lookup::Going,
                started_at: 0,
                asked_at: None,
                confirmed: false,
                receipt: false,
                at,
                changed: at,
                delivery: None,
                next_seq: 0,
            });
            offered.push((id, self.cards.len() - 1));
        }
        for (id, card) in offered {
            self.push_alert(id, Source::Card(card));
            self.feed.push("goals", "item", id.to_string(), at);
        }
    }

    pub(super) fn apply_decided(
        &mut self,
        card: usize,
        send: Option<Dispatch>,
        at: u64,
    ) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if row.state != CardState::Open {
            return Err("the card was closed");
        }
        let (item, approved) = (row.id, send.is_some());
        if let Some(send) = send {
            let goal = self.goals[row.goal].id;
            if !row.withdrawn && dispatch_of(goal, &row.act, send.attempt) != send {
                return Err("another send was approved");
            }
            row.dispatch = Some(send);
            let work = &mut self.goals[row.goal].work;
            let run = work
                .goal
                .start(row.step)
                .map_err(|_| "the step was not ready")?;
            let approval = permit::ApprovalId::new(row.id.to_string()).expect("validated card id");
            self.service
                .outbox
                .approve(&permit::Asker::OwnerCard, approval.clone(), row.act.clone())
                .map_err(|_| "the approval was taken")?;
            let delivery = self
                .service
                .begin_send(
                    work,
                    run,
                    &row.act,
                    Some(&approval),
                    &Checked(&row.act.account),
                )
                .map_err(|_| "the send was blocked")?;
            row.delivery = Some(delivery);
            row.state = CardState::Sending;
            row.started_at = at;
        } else {
            row.state = CardState::Rejected;
        }
        self.decisions.push(Decision { item, approved, at });
        self.card_changed(card, at);
        Ok(())
    }

    pub(super) fn apply_reconsidered(&mut self, card: usize, at: u64) -> Result<(), &'static str> {
        if !self.has_open_rejection(&self.cards[card]) {
            return Err("no rejection to take back");
        }
        self.cards[card].state = CardState::Open;
        self.card_changed(card, at);
        Ok(())
    }

    pub(super) fn apply_sent(
        &mut self,
        card: usize,
        result: SendResult,
        at: u64,
    ) -> Result<(), &'static str> {
        const CLOSED: &str = "the send was settled";
        let row = &mut self.cards[card];
        let goal = row.goal;
        let work = &mut self.goals[goal].work;
        let delivery = row.delivery.as_ref().ok_or("nothing was sent")?;
        match row.state {
            CardState::Sending => {
                let report = match result {
                    SendResult::Accepted(_) => permit::Report::Done,
                    SendResult::NotSent => permit::Report::NotDone,
                    SendResult::Unknown => permit::Report::Unclear,
                    SendResult::Altered => return Err("a send cannot report this of itself"),
                };
                self.service
                    .report_send(work, delivery, report, Outputs::new())
                    .map_err(|_| CLOSED)?;
            }
            CardState::Unknown => {
                let finding = match result {
                    SendResult::Accepted(_) => permit::Finding::Accepted,
                    SendResult::NotSent => permit::Finding::NotAccepted,
                    SendResult::Unknown => permit::Finding::Inconclusive,
                    SendResult::Altered => permit::Finding::Altered,
                };
                let attempt = self
                    .service
                    .outbox
                    .receipt(&permit::ActKey::of(&row.act))
                    .ok_or(CLOSED)?
                    .latest()
                    .number;
                let check = permit::ReceiverCheck {
                    attempt,
                    account: row.act.account.clone(),
                    finding,
                };
                self.service
                    .reconcile(work, delivery, &check, Outputs::new())
                    .map_err(|_| CLOSED)?;
            }
            _ => return Err(CLOSED),
        }
        row.state = match &result {
            SendResult::Accepted(_) => CardState::Sent,
            SendResult::NotSent => CardState::NotSent,
            SendResult::Unknown | SendResult::Altered => CardState::Unknown,
        };
        match result {
            SendResult::Accepted(reference) => {
                row.receipt = !reference.trim().is_empty();
                self.prove_send(goal, reference, at);
            }
            SendResult::Altered => {
                row.lookup = Lookup::Altered;
                let id = row.altered();
                let text = format!(
                    "What arrived at {} is not what you approved. I will not send it again, and the goal is not done.",
                    row.target()
                );
                self.push_note(id, text, Origin::Report, at);
            }
            SendResult::NotSent | SendResult::Unknown => {}
        }
        self.card_changed(card, at);
        self.offer_cards(goal, at);
        Ok(())
    }

    /// What went out for a step, once its receipt is there.
    pub(super) fn send_result(&self, goal: usize, step: StepId) -> Option<StepResult> {
        let sent =
            |card: &&Card| (card.goal, card.step) == (goal, step) && card.state == CardState::Sent;
        self.cards.iter().find(sent).map(|card| StepResult::Send {
            step,
            target: card.target(),
            subject: card.mail.subject.clone(),
            body: card.mail.send.body.clone(),
            attachments: card.act.attachments.clone(),
        })
    }

    pub(super) fn apply_outcome_asked(&mut self, card: usize, at: u64) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Going) {
            return Err("the outcome was not open");
        }
        row.lookup = Lookup::Asked;
        row.asked_at = Some(at);
        let text = if row.withdrawn {
            "I could not find out whether a message that you approved went out. You withdrew the request behind it, so I no longer know whom it was for. Look at what you sent, then answer the question in your list. I will not send it again by myself.".into()
        } else {
            format!(
                "I could not find out whether the message to {} went out. Look there, then answer the question in your list. I will not send it again by myself.",
                row.target()
            )
        };
        let question = row.question();
        self.push_note(question, text, Origin::Report, at);
        self.card_changed(card, at);
        Ok(())
    }

    pub(super) fn apply_outcome_answered(
        &mut self,
        card: usize,
        sent: bool,
        at: u64,
    ) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Asked) {
            return Err("the outcome was not asked for");
        }
        let item = row.question();
        let goal = row.goal;
        if sent {
            let delivery = row.delivery.as_ref().ok_or("nothing was sent")?;
            self.service
                .confirm_send(
                    &mut self.goals[goal].work,
                    delivery,
                    &permit::Asker::OwnerCard,
                    Outputs::new(),
                )
                .map_err(|_| "the send was settled")?;
            row.state = CardState::Sent;
            row.confirmed = true;
            self.prove_send(goal, "confirmed by the owner".into(), at);
        } else {
            row.lookup = Lookup::Unconfirmed;
        }
        self.decisions.push(Decision {
            item,
            approved: sent,
            at,
        });
        self.card_changed(card, at);
        self.offer_cards(goal, at);
        Ok(())
    }

    fn card_changed(&mut self, card: usize, at: u64) {
        let row = &mut self.cards[card];
        row.next_seq += 1;
        row.changed = at;
        let (id, goal) = (row.id, row.goal);
        let question = (row.asked_at.is_some()).then(|| row.question());
        for id in [Some(id), question].into_iter().flatten() {
            self.feed.push("goals", "item", id.to_string(), at);
        }
        self.goal_changed(goal, at);
    }

    pub(crate) fn card(&self, id: Uuid) -> Option<usize> {
        self.cards.iter().position(|card| card.id == id)
    }

    /// The card whose outcome the item `id` asks for.
    pub(crate) fn question(&self, id: Uuid) -> Option<usize> {
        let asks = |card: &Card| card.asked_at.is_some() && card.question() == id;
        self.cards.iter().position(asks)
    }

    fn record_send(&mut self, card: usize, result: SendResult) -> Result<(), Fault> {
        let state = match &result {
            SendResult::Accepted(reference) => SendState::Arrived {
                proven: !reference.trim().is_empty(),
            },
            SendResult::NotSent => SendState::NotSent,
            SendResult::Unknown | SendResult::Altered => SendState::Out,
        };
        // Without it the ledger still says that it may have arrived. The next start repeats it.
        let _ = self.tell_ledger(card, state);
        self.record_card(card, Entry::Sent { result, at: now() })
    }

    pub(super) fn reconsider(&mut self, card: usize) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.cards[card].id,
            log_seq: self.cards[card].next_seq,
        };
        self.record(key, Entry::Reconsidered { at: now() })
    }

    fn record_card(&mut self, card: usize, entry: Entry) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.cards[card].id,
            log_seq: self.cards[card].next_seq,
        };
        self.record_or_stop(key, entry)
    }

    /// Writes what became of a card's send into the ledger.
    fn tell_ledger(&mut self, card: usize, state: SendState) -> Result<(), Fault> {
        let card = &self.cards[card];
        let Some(send) = card.dispatch else {
            return Ok(());
        };
        let keys = SendKeys {
            act: send.act,
            card: card.id,
        };
        let ledger = self.store.sends();
        let attempt = match (send.attempt, state) {
            // The attempt was another card's, and only its arrival says something about it.
            (0, SendState::Arrived { .. }) => match ledger.standing(keys)?.0 {
                Some((attempt, SendState::Out)) => attempt,
                _ => return Ok(()),
            },
            (0, _) => return Ok(()),
            (attempt, _) => attempt,
        };
        ledger.note(keys, attempt, state)
    }

    /// Tells the ledger what the journal has of the sends of one act, or of all. It can lack one that
    /// went out before there was a ledger, and a result that it could not take at the time.
    fn bring_up_ledger(&mut self, act: Option<[u8; 32]>) -> Result<(), Fault> {
        for index in 0..self.cards.len() {
            let card = &self.cards[index];
            if act.is_some_and(|act| card.dispatch.is_none_or(|send| send.act != act)) {
                continue;
            }
            let state = match card.state {
                CardState::Sending | CardState::Unknown => SendState::Out,
                CardState::Sent => SendState::Arrived {
                    proven: card.receipt || card.confirmed,
                },
                CardState::NotSent => SendState::NotSent,
                CardState::Open | CardState::Rejected | CardState::Withdrawn => continue,
            };
            self.tell_ledger(index, state)?;
        }
        Ok(())
    }

    /// The number under which an approved act goes out now, or else what the approval comes to
    /// without sending anything.
    fn next_attempt(&mut self, keys: SendKeys) -> Result<Result<u32, SendResult>, Fault> {
        self.bring_up_ledger(Some(keys.act))?;
        let (act, card) = self.store.sends().standing(keys)?;
        Ok(match (act, card) {
            (Some((_, SendState::Arrived { proven })), _) => Err(arrived(proven)),
            (Some((_, SendState::Out)), _) => Err(SendResult::Unknown),
            (Some((last, _)), None) => Ok(last + 1),
            (Some((last, _)), Some((other, SendState::NotSent))) => Ok(last.max(other) + 1),
            (None, None) => Ok(1),
            // The receiver may know the card's ID from other content, so this one needs a new card.
            (_, Some(_)) => Err(SendResult::NotSent),
        })
    }

    /// What the ledger knows of a send that the journal has no end of.
    fn end_in_ledger(&mut self, card: usize) -> Option<SendResult> {
        let row = &self.cards[card];
        let (send, sending) = (row.dispatch?, row.state == CardState::Sending);
        let keys = SendKeys {
            act: send.act,
            card: row.id,
        };
        match self.store.sends().standing(keys).ok()?.0 {
            Some((_, SendState::Arrived { proven })) => Some(arrived(proven)),
            // An attempt is only begun when the ones before it did not go out.
            Some((last, SendState::NotSent)) if last >= send.attempt => Some(SendResult::NotSent),
            // The core ended before it could say that this approval sends nothing.
            None if sending && send.attempt == 0 => Some(SendResult::NotSent),
            _ => None,
        }
    }

    fn is_withdrawn(&mut self, card: usize) -> Result<bool, Fault> {
        self.store.is_withdrawn(self.cards[card].origin)
    }

    /// Whether `send` could repeat one whose request was withdrawn. The outbox compares contents,
    /// which are gone there.
    fn repeats_withdrawn(&self, send: &Dispatch) -> bool {
        self.cards.iter().any(|card| {
            let Some(earlier) = card.dispatch.filter(|_| card.withdrawn) else {
                return false;
            };
            match card.state {
                CardState::Sent => earlier.act == send.act,
                CardState::Sending | CardState::Unknown => {
                    earlier.act == send.act || earlier.receiver == send.receiver
                }
                _ => false,
            }
        })
    }

    fn approved(&self, card: usize) -> ApprovedSend {
        let card = &self.cards[card];
        ApprovedSend {
            id: card.id,
            act: card.act.clone(),
            subject: card.mail.subject.clone(),
            body: card.mail.send.body.clone(),
            attachments: card.mail.attachments.clone(),
            started_at: card.started_at,
        }
    }

    /// The goal no longer needs the approvals that nobody has answered.
    pub(super) fn withdraw_cards(&mut self, goal: usize, at: u64) {
        for card in &mut self.cards {
            if card.goal == goal && card.state == CardState::Open {
                card.state = CardState::Withdrawn;
                card.changed = at;
                self.feed.push("goals", "item", card.id.to_string(), at);
            }
        }
    }
}

fn no_ledger(fault: Fault) -> Refusal {
    let text = format!(
        "the ledger of sends cannot be used, so nothing was sent and the approval is still needed: {}",
        fault.message
    );
    Refusal::new(409, "send_blocked", text)
}

impl Engine {
    /// Looks for the sends whose outcome is unknown, at growing intervals. What cannot be
    /// settled in time goes to the owner, once.
    pub(super) fn look_up_sends(&self) {
        let mut waits: HashMap<Uuid, (Instant, Duration)> = HashMap::new();
        let mut core = self.core();
        while !core.closing {
            let first = core.config.lookup_pause;
            let open = |card: &Card| {
                card.state == CardState::Unknown && card.lookup == Lookup::Going && !card.withdrawn
            };
            let ready = core.phase == Phase::Ready;
            let due = core
                .cards
                .iter()
                .enumerate()
                .filter(|(_, card)| ready && open(card))
                .map(|(index, card)| {
                    let start = || (Instant::now() + first, first);
                    let (at, pause) = *waits.entry(card.id).or_insert_with(start);
                    (at, index, pause)
                })
                .min();
            let Some((at, card, pause)) = due else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            let left = at.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                core = self.wait(core, left);
                continue;
            }
            let send = core.approved(card);
            let result;
            (core, result) = self.look_up(core, card, &send);
            if core.closing || core.phase != Phase::Ready {
                continue;
            }
            if core.cards[card].withdrawn {
                let _ = core.record_card(card, Entry::OutcomeAsked { at: now() });
                self.changed.notify_all();
                continue;
            }
            if !open(&core.cards[card]) {
                continue;
            }
            let limit = core.config.lookup_limit.as_millis() as u64;
            // A failure is kept in the phase, which every reader sees.
            let _ = match result {
                Some(result) => core.record_send(card, result),
                None if now() >= send.started_at.saturating_add(limit) => {
                    core.record_card(card, Entry::OutcomeAsked { at: now() })
                }
                None => {
                    let pause = (pause * 2).min(SELDOM);
                    waits.insert(send.id, (Instant::now() + pause, pause));
                    continue;
                }
            };
            self.changed.notify_all();
        }
    }

    /// Looks for a send without holding the core. `None` when the receiver's record does not tell.
    /// It stays unknown, which blocks a repeat. A card whose request was withdrawn meanwhile is
    /// marked so, and then only the owner can tell, as after a restart.
    fn look_up<'a>(
        &'a self,
        mut core: MutexGuard<'a, Core>,
        card: usize,
        send: &ApprovedSend,
    ) -> (MutexGuard<'a, Core>, Option<SendResult>) {
        let mut result = None;
        let mut withdrawn = core.is_withdrawn(card);
        if let Ok(false) = withdrawn {
            drop(core);
            result = self.find(send);
            core = self.core();
            withdrawn = core.is_withdrawn(card);
        }
        if let Ok(true) = withdrawn {
            core.cards[card].withdrawn = true;
        }
        // The record is read from the time of this approval on. When an earlier one sent it, nobody
        // knows since when or under which card, so a record without it proves nothing.
        let own = core.cards[card]
            .dispatch
            .is_some_and(|send| send.attempt > 0);
        let result = result.filter(|result| own || *result != SendResult::NotSent);
        // Without an answer from the store it is looked for again later.
        (core, result.filter(|_| matches!(withdrawn, Ok(false))))
    }

    fn find(&self, send: &ApprovedSend) -> Option<SendResult> {
        match guarded(|| self.runtime.find(send)) {
            Ok(permit::Finding::Accepted) => Some(SendResult::Accepted(
                "found in the receiver's record".into(),
            )),
            Ok(permit::Finding::NotAccepted) => Some(SendResult::NotSent),
            Ok(permit::Finding::Altered) => Some(SendResult::Altered),
            Ok(permit::Finding::Inconclusive) | Err(_) => None,
        }
    }

    /// Answers an approval card once, or the question whether a send went out. Approving a
    /// card sends before it returns. Approving the question only confirms and sends nothing.
    pub(crate) fn decide(&self, id: Uuid, approve: bool) -> Result<(), Refusal> {
        let not_open = || Refusal::new(409, "not_open", "the approval was answered or withdrawn");
        let mut core = self.core();
        core.ready()?;
        if let Some(card) = core.question(id) {
            let row = &core.cards[card];
            if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Asked) {
                return Err(not_open());
            }
            if approve {
                // The next start repeats it if it fails.
                let _ = core.tell_ledger(card, SendState::Arrived { proven: true });
            }
            let row = &core.cards[card];
            let key = LogKey {
                request_id: row.id,
                log_seq: row.next_seq,
            };
            let entry = Entry::OutcomeAnswered {
                sent: approve,
                at: now(),
            };
            core.record(key, entry)?;
            drop(core);
            self.changed.notify_all();
            return Ok(());
        }
        let card = core
            .card(id)
            .ok_or_else(|| Refusal::new(404, "unknown_item", "no such approval"))?;
        if core.cards[card].state != CardState::Open {
            return Err(not_open());
        }
        let mut known = None;
        let send = if approve {
            let act = core.cards[card].act.clone();
            drop(core);
            let controller = self.runtime.controller(&act.account);
            core = self.core();
            core.ready()?;
            if core.cards[card].state != CardState::Open {
                return Err(not_open());
            }
            if controller != Some(permit::Controller::Owner) {
                return Err(Refusal::new(
                    409,
                    "sender_not_verified",
                    "the account is not confirmed to be the owner's",
                ));
            }
            // What goes out is made from this content, so it must still be what the card showed.
            let row = &core.cards[card];
            if act_of(&core.goals[row.goal].work, &row.mail) != act {
                return Err(Refusal::new(
                    409,
                    "send_blocked",
                    "the content is not what the approval shows",
                ));
            }
            // Try it on a copy, so that a blocked act does not use up its approval.
            let mut outbox = core.service.outbox.clone();
            let trial = permit::ApprovalId::new(id.to_string()).expect("validated card id");
            outbox
                .approve(&permit::Asker::OwnerCard, trial.clone(), act.clone())
                .map_err(|_| not_open())?;
            let blocked =
                |blocked: permit::Blocked| Refusal::new(409, "send_blocked", blocked.to_string());
            outbox
                .begin(&act, Some(&trial), &Checked(&act.account))
                .map_err(blocked)?;
            let mut send = dispatch_of(core.goals[row.goal].id, &act, 0);
            if core.repeats_withdrawn(&send) {
                return Err(blocked(permit::Blocked::OutcomeUnknown));
            }
            let keys = SendKeys {
                act: send.act,
                card: id,
            };
            match core.next_attempt(keys).map_err(no_ledger)? {
                Ok(attempt) => send.attempt = attempt,
                Err(result) => known = Some(result),
            }
            Some(send)
        } else {
            None
        };
        let key = LogKey {
            request_id: id,
            log_seq: core.cards[card].next_seq,
        };
        let entry = Entry::Decided { send, at: now() };
        core.record(key, entry)?;
        let Some(dispatch) = send else {
            drop(core);
            self.changed.notify_all();
            return Ok(());
        };
        if let Some(result) = known {
            let recorded = core.record_send(card, result);
            drop(core);
            self.changed.notify_all();
            return Ok(recorded?);
        }
        let keys = SendKeys {
            act: dispatch.act,
            card: id,
        };
        if let Err(fault) = core.store.sends().begin(keys, dispatch.attempt) {
            // Nothing went out, and the owner gets a new card.
            let recorded = core.record_send(card, SendResult::NotSent);
            drop(core);
            self.changed.notify_all();
            recorded?;
            return Err(no_ledger(fault));
        }
        let send = core.approved(card);
        drop(core);
        self.changed.notify_all();
        let result = match catch_unwind(AssertUnwindSafe(|| self.runtime.send(&send))) {
            Ok(Ok(reference)) => SendResult::Accepted(reference),
            Ok(Err(fault)) if fault.kind != FaultKind::OutcomeUnknown => SendResult::NotSent,
            Ok(Err(_)) | Err(_) => SendResult::Unknown,
        };
        let recorded = self.core().record_send(card, result);
        self.changed.notify_all();
        recorded.map_err(|fault| {
            Refusal::new(
                409,
                "outcome_unknown",
                format!("it may have been sent, but the result was not recorded: {fault}"),
            )
        })
    }

    /// Settles what the last run left between an approval and its receipt. A send that was cut off
    /// is unknown first, and only then looked for. Nothing is sent again here.
    pub(super) fn settle_open_sends<'a>(
        &'a self,
        mut core: MutexGuard<'a, Core>,
    ) -> Result<MutexGuard<'a, Core>, Fault> {
        // Without the ledger no mail goes out, and everything else goes on.
        let _ = core.bring_up_ledger(None);
        for card in 0..core.cards.len() {
            let open = matches!(
                core.cards[card].state,
                CardState::Sending | CardState::Unknown
            );
            if open
                && core.cards[card].lookup != Lookup::Altered
                && let Some(result) = core.end_in_ledger(card)
            {
                core.record_send(card, result)?;
                continue;
            }
            if core.cards[card].state == CardState::Sending {
                core.record_send(card, SendResult::Unknown)?;
            }
            if core.cards[card].state != CardState::Unknown
                || core.cards[card].lookup == Lookup::Altered
            {
                continue;
            }
            let mut result = None;
            if !core.cards[card].withdrawn {
                let send = core.approved(card);
                (core, result) = self.look_up(core, card, &send);
            }
            if let Some(result) = result {
                core.record_send(card, result)?;
            } else if core.cards[card].withdrawn && core.cards[card].lookup == Lookup::Going {
                // Nothing is left to compare the receiver's record with, so only the owner can tell.
                core.record_card(card, Entry::OutcomeAsked { at: now() })?;
            }
        }
        Ok(core)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::engine::Config;
    use crate::engine::tests::Sends;

    #[test]
    fn content_that_differs_from_the_approved_card_is_not_sent() {
        let mail = MailDraft {
            send: SendDraft {
                step: 1,
                account: AccountId::new("owner@").unwrap(),
                target: TargetId::new("mail").unwrap(),
                recipient: RecipientId::new("team").unwrap(),
                body: "Here it is.".into(),
            },
            subject: "The guide".into(),
            attachments: vec![MailFile {
                name: "guide.pdf".into(),
                mime: "application/pdf".into(),
                bytes: (*b"abc").into(),
            }],
        };
        type Change = fn(&mut MailDraft);
        let changes: [(&str, Change); 7] = [
            ("recipient", |mail| {
                mail.send.recipient = RecipientId::new("rival").unwrap()
            }),
            ("subject", |mail| mail.subject.push('!')),
            ("body", |mail| mail.send.body.push('!')),
            ("file name", |mail| mail.attachments[0].name.push('!')),
            ("file type", |mail| mail.attachments[0].mime.push('!')),
            ("file bytes", |mail| {
                mail.attachments[0].bytes = (*b"abd").into()
            }),
            ("no file", |mail| mail.attachments.clear()),
        ];
        for (what, change) in changes {
            let sends = Sends::default();
            let engine = Engine::new(
                Config::default(),
                Box::new(MemoryStore::default()),
                Box::new(MemoryChannels::default()),
                Box::new(sends.clone()),
                Box::new(NoWorkers),
            )
            .unwrap();
            engine.start().unwrap();
            engine.ask(Uuid::NIL, "mail it", None, None, false).unwrap();
            let id = {
                let mut core = engine.core();
                let reply = Reply::Mail {
                    text: "I need your approval.".into(),
                    revises: None,
                    steps: vec![Step::new(1)],
                    sends: vec![mail.clone()],
                    jobs: vec![],
                };
                core.end_turn(0, Outcome::Reply(reply), now()).unwrap();
                change(&mut core.cards[0].mail);
                core.cards[0].id
            };
            let refused = engine.decide(id, true).unwrap_err();
            assert_eq!(refused.code, "send_blocked", "{what}");
            assert_eq!(sends.0.load(Ordering::SeqCst), 0, "{what}");
            // The refusal used nothing up: what the card showed can still go out.
            engine.core().cards[0].mail = mail.clone();
            engine.decide(id, true).unwrap();
            assert_eq!(sends.0.load(Ordering::SeqCst), 1, "{what}");
        }
    }

    #[test]
    fn a_receipt_settles_a_send_once_and_a_late_one_changes_nothing() {
        let accepted = || SendResult::Accepted("receipt".into());
        // Only a send that did not go out is offered again, and once.
        for (first, cards) in [(accepted(), 1), (SendResult::NotSent, 2)] {
            let sends = Sends::default();
            let engine = Engine::new(
                Config::default(),
                Box::new(MemoryStore::default()),
                Box::new(MemoryChannels::default()),
                Box::new(sends.clone()),
                Box::new(NoWorkers),
            )
            .unwrap();
            engine.start().unwrap();
            engine
                .ask(Uuid::NIL, "tell them", None, None, false)
                .unwrap();
            let mut core = engine.core();
            let reply = Reply::Goal {
                text: "I need your approval.".into(),
                revises: None,
                steps: vec![Step::new(1)],
                sends: vec![SendDraft {
                    step: 1,
                    account: AccountId::new("owner@").unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new("team").unwrap(),
                    body: "Here it is.".into(),
                }],
                jobs: vec![],
            };
            core.end_turn(0, Outcome::Reply(reply), now()).unwrap();
            let send = Some(dispatch_of(core.goals[0].id, &core.cards[0].act, 1));
            core.record_card(0, Entry::Decided { send, at: now() })
                .unwrap();
            core.record_send(0, SendResult::Unknown).unwrap();
            core.record_send(0, first.clone()).unwrap();
            let seen = |core: &Core| {
                let cards = core.cards.iter();
                let cards: Vec<_> = cards
                    .map(|card| (card.state.clone(), card.next_seq))
                    .collect();
                (cards, core.goals[0].work.goal.state(1))
            };
            let settled = seen(&core);
            assert_eq!(settled.0.len(), cards, "{first:?}");
            for late in [
                first.clone(),
                accepted(),
                SendResult::NotSent,
                SendResult::Unknown,
                SendResult::Altered,
            ] {
                assert!(core.apply_sent(0, late.clone(), now()).is_err(), "{late:?}");
                assert_eq!(seen(&core), settled, "{late:?} after {first:?}");
            }
            assert_eq!(sends.0.load(Ordering::SeqCst), 0);
        }
    }
}
