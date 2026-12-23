use std::collections::BTreeSet;
use std::fmt::Display;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use crate::RETRY;
use crate::delivery::{Delivery, Message};
use crate::error::Error;
use crate::files::{Body, Fetched};
use crate::inbound::{Inbound, Origin};
use crate::outgoing::Card;
use crate::receipts::Receipts;

const MAX_MESSAGE_UTF16: usize = 4096;
/// How often at most the chat is brought up to date once it shows an unfinished message.
const REFRESH: Duration = Duration::from_secs(5);
/// The message that stops the replies the bridge is waiting for.
const STOP: &str = "/stop";
/// About 30 seconds of [`RETRY`]: a message the store can never take must not hold back the later ones.
const MAX_CORE_FAILURES: u32 = 30;

/// One update of the bot, with the card its message replies to.
pub(crate) struct Update {
    pub(crate) id: i64,
    pub(crate) card: Option<Card>,
    pub(crate) update: Value,
}

type Save<'a> = &'a (dyn Fn(&Delivery) -> Result<(), Error> + Sync);

pub(crate) struct Client {
    pub(crate) http: reqwest::Client,
    /// `<bot api>/bot<token>`; never printed.
    pub(crate) bot: String,
    /// `<bot api>/file/bot<token>`; never printed.
    pub(crate) files: String,
    /// The bot's own number, the public part of its token.
    pub(crate) bot_id: i64,
    pub(crate) app_token: String,
    pub(crate) core: String,
    pub(crate) agent: String,
    /// Where the owner opens the app, for the cards only the app can answer.
    pub(crate) app: Option<Url>,
    pub(crate) owner: i64,
    /// How long an answer may take before the chat shows its unfinished message.
    pub(crate) preview_after: Duration,
}

impl Client {
    pub(crate) fn log(&self, line: impl Display) {
        eprintln!("lina-telegram: {}: {line}", self.agent);
    }

    /// Calls again after the wait when flood control refuses the call.
    pub(crate) async fn bot_api(
        &self,
        method: &'static str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        loop {
            match self.bot_api_once(method, &body, timeout).await {
                Err(Error::Flooded(wait)) => tokio::time::sleep(wait).await,
                done => return done,
            }
        }
    }

    pub(crate) async fn bot_api_once(
        &self,
        method: &'static str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        let resp = self
            .http
            .post(format!("{}/{method}", self.bot))
            .json(body)
            .timeout(timeout)
            .send()
            .await
            .map_err(Error::http)?;
        let mut reply: Value = resp.json().await.map_err(Error::http)?;
        if reply["ok"].as_bool() == Some(true) && !reply["result"].is_null() {
            return Ok(reply["result"].take());
        }
        if let Some(secs) = reply["parameters"]["retry_after"].as_u64() {
            return Err(Error::Flooded(Duration::from_secs(secs)));
        }
        let description = reply["description"].as_str().unwrap_or_default().to_owned();
        // A server error says nothing about whether the call took effect.
        Err(if reply["error_code"].as_u64() >= Some(500) {
            Error::Failed {
                method,
                description,
            }
        } else {
            Error::Refused {
                method,
                description,
            }
        })
    }

    pub(crate) fn core_post(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/{route}", self.core))
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
    }

    pub(crate) fn core_get(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/{route}", self.core))
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
    }

    async fn parts(&self, inbound: &Inbound) -> Result<Vec<Value>, Error> {
        let mut parts = Vec::new();
        if let Some(words) = &inbound.words {
            parts.push(match &inbound.forwarded {
                Some(Origin { from, date }) => {
                    let mut part = json!({"type": "forwarded", "text": words, "from": from});
                    if let Some(date) = date {
                        part["date"] = json!(date);
                    }
                    part
                }
                None => json!({"type": "text", "text": words}),
            });
        }
        if let Some(file) = &inbound.attachment {
            let Fetched { path, body } = self.fetch(&file.file_id).await?;
            parts.push(match body {
                Body::Inline(bytes) => file.inline_part(&path, &bytes),
                Body::Spooled(spool) => {
                    self.store(&spool).await?;
                    file.stored_part(&path, &spool)
                }
            });
        }
        Ok(parts)
    }

    /// The id the core knows this message by. The same update always gives the same one, so the core takes a repeat
    /// once. The chat's own message number is in it because Telegram may start update ids over after a quiet week.
    fn message_id(&self, update: i64, inbound: &Inbound) -> Uuid {
        let Inbound { chat, message, .. } = inbound;
        let digest = Sha256::digest(format!(
            "lina-telegram:{}:{update}:{chat}:{message}",
            self.bot_id
        ));
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        uuid::Builder::from_custom_bytes(id).into_uuid()
    }

    /// Asks until the core answers: a lost answer or a 5xx does not say whether it took the message, and its id makes
    /// asking again safe. Gives up after [`MAX_CORE_FAILURES`] 5xx with no working look at the history between them.
    /// `accepted` is dropped once the core has the message in its place, or will not take it.
    async fn talk(
        &self,
        route: &str,
        message: &Value,
        accepted: oneshot::Sender<()>,
        reply: &mut Delivery,
        save: Save<'_>,
    ) -> Result<Vec<Message>, Error> {
        let mut accepted = Some(accepted);
        let mut failures = 0;
        loop {
            match self
                .ask_core(route, message, &mut accepted, &mut failures, reply, save)
                .await
            {
                Err(error @ Error::CoreFailed(_)) => {
                    self.log(&error);
                    failures += 1;
                    if failures == MAX_CORE_FAILURES {
                        return Err(Error::KeepsFailing);
                    }
                }
                Err(error @ (Error::Http(_) | Error::CutOff)) => {
                    self.log(&error);
                    failures = 0;
                }
                answered => return answered,
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    async fn ask_core(
        &self,
        route: &str,
        message: &Value,
        accepted: &mut Option<oneshot::Sender<()>>,
        failures: &mut u32,
        reply: &mut Delivery,
        save: Save<'_>,
    ) -> Result<Vec<Message>, Error> {
        let resp = self
            .core_post(route)
            .json(message)
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        // The core orders a message before it starts to answer.
        drop(accepted.take());
        let mut body = resp.bytes_stream();
        let mut tick = tokio::time::interval_at(
            Instant::now() + self.preview_after,
            self.preview_after.min(REFRESH),
        );
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (mut unread, mut said) = (Vec::new(), Vec::new());
        let mut writing = Message::default();
        loop {
            let chunk = tokio::select! {
                chunk = body.next() => chunk,
                _ = tick.tick() => {
                    self.preview(reply, &writing.text, save).await?;
                    continue;
                }
            };
            unread.extend_from_slice(&chunk.ok_or(Error::CutOff)?.map_err(Error::http)?);
            while let Some(end) = unread.windows(2).position(|w| w == b"\n\n") {
                let block: Vec<u8> = unread.drain(..end + 2).collect();
                let Some((name, data)) = event(&String::from_utf8_lossy(&block)) else {
                    continue;
                };
                match name.as_str() {
                    "talk.started" if data["delivery"] == "duplicate" => {
                        let message = data["message_id"].as_str().unwrap_or_default();
                        return self.answered_before(route, message, failures).await;
                    }
                    // The core completes its own messages only when the turn ends, but starts one only after the last.
                    "message.started" => {
                        let whole = std::mem::take(&mut writing);
                        self.say(reply, &mut said, whole, save).await?;
                    }
                    "assistant.delta" => {
                        writing.id = data["message_id"].as_str().unwrap_or_default().to_owned();
                        writing.text += data["delta"].as_str().unwrap_or_default();
                    }
                    "assistant.completed" => {
                        writing = Message::default();
                        let whole = Message::new(&data["message_id"], &data["content"]);
                        self.say(reply, &mut said, whole, save).await?;
                    }
                    "error" => said.push(Message::new(&Value::Null, &data["message"])),
                    "done" => {
                        // A stopped or failed answer keeps what it had said.
                        note(&mut said, writing);
                        return Ok(said);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Sends a message of an answer that goes on.
    async fn say(
        &self,
        reply: &mut Delivery,
        said: &mut Vec<Message>,
        whole: Message,
        save: Save<'_>,
    ) -> Result<(), Error> {
        reply.push(&whole);
        note(said, whole);
        match self.send(reply, save).await {
            Err(error @ Error::Receipts(_)) => Err(error),
            // What is left goes out with the rest of the answer.
            Err(error) => {
                self.log(error);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// The core answers a repeat with no reply of its own; the history has the first one's. A look that works sets
    /// `failures` back. The `duplicate` before it does not: a history that always fails must not hold back the bot.
    async fn answered_before(
        &self,
        route: &str,
        message: &str,
        failures: &mut u32,
    ) -> Result<Vec<Message>, Error> {
        loop {
            let resp = self.core_get(route).send().await.map_err(Error::http)?;
            if !resp.status().is_success() {
                return Err(refusal(resp).await);
            }
            let history: Value = resp.json().await.map_err(Error::http)?;
            *failures = 0;
            let mut entries = history["messages"].as_array().into_iter().flatten();
            // A message the core sent on to a goal is not among them and gets no reply here.
            let Some(own) = entries.find(|entry| entry["id"] == message) else {
                return Ok(Vec::new());
            };
            // The message that opened the turn gets the reply to both.
            if !own["steered_into"].is_null() {
                return Ok(Vec::new());
            }
            match own["state"].as_str() {
                Some("queued" | "running") => tokio::time::sleep(RETRY).await,
                Some(ended @ ("complete" | "interrupted")) => {
                    // Not up to the next user entry: the person may have steered this turn, and a turn the core
                    // opened by itself shows none.
                    let mut said: Vec<Message> = entries
                        .filter(|entry| {
                            entry["role"] == "assistant" && entry["turn_id"] == own["turn_id"]
                        })
                        .map(|entry| Message::new(&entry["id"], &entry["content"]))
                        .collect();
                    // A core that stopped with the turn running leaves it interrupted, and no one else tells the owner.
                    if ended == "interrupted" {
                        said.push(Message::from(&Error::Unanswered));
                    }
                    return Ok(said);
                }
                Some(_) => return Err(Error::Unanswered),
                None => return Ok(Vec::new()),
            }
        }
    }

    /// Stops the turns that `messages` opened, and what waits behind them. One that ended or opened none is unaffected.
    async fn stop(&self, agent: &str, messages: &[Uuid]) -> Result<(), Error> {
        for message in messages {
            let target = format!("agent:{agent}:{}", message.simple());
            loop {
                let asked = self
                    .core_post(&format!("agents/{agent}/talk/stop"))
                    .query(&[("message_id", &target)])
                    .send()
                    .await;
                match asked {
                    Ok(resp) if resp.status().is_success() => break,
                    Ok(resp) => return Err(refusal(resp).await),
                    Err(error) => self.log(Error::http(error)),
                }
                tokio::time::sleep(RETRY).await;
            }
        }
        Ok(())
    }

    /// Waits for the message `ahead` to be accepted by the core, so messages reach a turn in the order they were sent.
    pub(crate) async fn take(
        &self,
        receipts: &Mutex<Receipts>,
        Update { id, card, update }: Update,
        ahead: oneshot::Receiver<()>,
        accepted: oneshot::Sender<()>,
        waiting: &Mutex<BTreeSet<Uuid>>,
    ) -> Result<(), Error> {
        // Nothing is ever sent: the other end is dropped.
        let _ = ahead.await;
        let receipts = || receipts.lock().unwrap_or_else(PoisonError::into_inner);
        let msg = &update["message"];
        if msg["from"]["id"].as_i64() != Some(self.owner) {
            return Ok(());
        }
        let Some(inbound) = Inbound::from_message(msg) else {
            return Ok(());
        };
        let Some(mut held) = receipts().take(id, &self.agent)? else {
            return Ok(());
        };
        let mut reply = match held.reply.take() {
            Some(reply) => reply.resumed(),
            None => Delivery::begin(inbound.chat),
        };
        if reply.is_open() {
            let waiting = || waiting.lock().unwrap_or_else(PoisonError::into_inner);
            let answered = if inbound.is_only(STOP) {
                let messages: Vec<Uuid> = waiting().iter().copied().collect();
                self.stop(&held.agent, &messages).await.map(|()| Vec::new())
            } else {
                match self.parts(&inbound).await {
                    Ok(parts) => {
                        let message = self.message_id(id, &inbound);
                        waiting().insert(message);
                        let save = |now: &Delivery| receipts().hold(id, &held, now);
                        let route = match &card {
                            Some(card) => format!("goals/items/{}/talk", card.item),
                            None => format!("agents/{}/talk", held.agent),
                        };
                        let body = json!({"id": message.to_string(), "parts": parts});
                        let answered = self.talk(&route, &body, accepted, &mut reply, &save).await;
                        waiting().remove(&message);
                        answered.map(|mut said| {
                            said.extend(card.filter(|c| c.app_only).map(|c| Message {
                                id: String::new(),
                                text: self.in_app(&c.item),
                            }));
                            said
                        })
                    }
                    Err(error) => Err(error),
                }
            };
            match answered {
                Ok(said) => reply.finish(&said),
                Err(error @ Error::Receipts(_)) => return Err(error),
                Err(error) => reply.fail(&error),
            }
        }
        let sent = loop {
            let save = |now: &Delivery| receipts().hold(id, &held, now);
            match self.send(&mut reply, save).await {
                Err(Error::Http(error)) => self.log(error),
                done => break done,
            }
            tokio::time::sleep(RETRY).await;
        };
        if let Err(error @ Error::Receipts(_)) = sent {
            return Err(error);
        }
        receipts().settle(id, held, &reply)?;
        sent
    }
}

pub(crate) async fn refusal(resp: reqwest::Response) -> Error {
    let (conflict, failed) = (
        resp.status() == StatusCode::CONFLICT,
        resp.status().is_server_error(),
    );
    let body: Value = resp.json().await.unwrap_or_default();
    if conflict && body["error"]["code"] == "not_open" {
        return Error::Settled;
    }
    let msg = body["error"]["message"]
        .as_str()
        .unwrap_or("no reason given")
        .to_owned();
    if failed {
        Error::CoreFailed(msg)
    } else {
        Error::Core(msg)
    }
}

fn event(block: &str) -> Option<(String, Value)> {
    let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name));
    let data = serde_json::from_str(field("data: ")?).unwrap_or_default();
    Some((field("event: ")?.to_owned(), data))
}

/// Adds `message` to what the core `said`, or puts its final words in place of the ones already there.
fn note(said: &mut Vec<Message>, message: Message) {
    if message.text.trim().is_empty() {
        return;
    }
    match said.iter_mut().find(|m| m.id == message.id) {
        Some(earlier) => *earlier = message,
        None => said.push(message),
    }
}

pub(crate) fn split(text: &str) -> Vec<&str> {
    let (mut parts, mut start, mut units) = (Vec::new(), 0, 0);
    for (idx, ch) in text.char_indices() {
        if units + ch.len_utf16() > MAX_MESSAGE_UTF16 {
            parts.push(&text[start..idx]);
            (start, units) = (idx, 0);
        }
        units += ch.len_utf16();
    }
    parts.push(&text[start..]);
    parts
}
