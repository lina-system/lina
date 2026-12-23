use std::fmt::Display;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::RETRY;
use crate::delivery::Delivery;
use crate::error::Error;
use crate::files::{Body, Fetched};
use crate::inbound::{Inbound, Origin};
use crate::receipts::Receipts;

const MAX_MESSAGE_UTF16: usize = 4096;
/// About 30 seconds of [`RETRY`]: a message the store can never take must not hold back the later ones.
const MAX_CORE_FAILURES: u32 = 30;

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
    pub(crate) owner: i64,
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

    /// Asks until the core answers: a lost answer or a 5xx does not say whether it took the message, and `id` makes
    /// asking again safe. Gives up after [`MAX_CORE_FAILURES`] 5xx with no working look at the history between them.
    async fn talk(&self, agent: &str, id: Uuid, parts: &[Value]) -> Result<Vec<String>, Error> {
        let mut failures = 0;
        loop {
            match self.ask_core(agent, id, parts, &mut failures).await {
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
        agent: &str,
        id: Uuid,
        parts: &[Value],
        failures: &mut u32,
    ) -> Result<Vec<String>, Error> {
        let resp = self
            .core_post(&format!("agents/{agent}/talk"))
            .json(&json!({"id": id.to_string(), "parts": parts}))
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        let events = events(&resp.text().await.map_err(Error::http)?);
        if !events.iter().any(|(name, _)| name == "done") {
            return Err(Error::CutOff);
        }
        let taken_before = events.iter().find_map(|(_, data)| {
            (data["delivery"] == "duplicate").then(|| data["message_id"].as_str())?
        });
        match taken_before {
            Some(message) => self.answered_before(agent, message, failures).await,
            None => Ok(answers(&events)),
        }
    }

    /// The core answers a repeat with no reply of its own; the history has the first one's. A look that works sets
    /// `failures` back. The `duplicate` before it does not: a history that always fails must not hold back the bot.
    async fn answered_before(
        &self,
        agent: &str,
        message: &str,
        failures: &mut u32,
    ) -> Result<Vec<String>, Error> {
        loop {
            let resp = self
                .core_get(&format!("agents/{agent}/talk"))
                .send()
                .await
                .map_err(Error::http)?;
            if !resp.status().is_success() {
                return Err(refusal(resp).await);
            }
            let history: Value = resp.json().await.map_err(Error::http)?;
            *failures = 0;
            let mut entries = history["messages"].as_array().into_iter().flatten();
            // A message the core sent on to a goal is not among them and gets no reply here.
            let Some(taken) = entries.find(|entry| entry["id"] == message) else {
                return Ok(Vec::new());
            };
            match taken["state"].as_str() {
                Some("queued" | "running") => tokio::time::sleep(RETRY).await,
                Some("complete") => {
                    // Not up to the next user entry: the person may have steered this turn, and a turn the core
                    // opened by itself shows none.
                    return Ok(entries
                        .filter(|entry| {
                            entry["role"] == "assistant" && entry["turn_id"] == taken["turn_id"]
                        })
                        .filter_map(|entry| words(&entry["content"]))
                        .collect());
                }
                // A core that stopped with the turn running leaves it interrupted, and no one else tells the owner.
                Some(_) => return Err(Error::Unanswered),
                None => return Ok(Vec::new()),
            }
        }
    }

    pub(crate) async fn take(&self, receipts: &mut Receipts, update: &Value) -> Result<(), Error> {
        let Some(id) = update["update_id"].as_i64() else {
            return Ok(());
        };
        let msg = &update["message"];
        if msg["from"]["id"].as_i64() != Some(self.owner) {
            return Ok(());
        }
        let Some(inbound) = Inbound::from_message(msg) else {
            return Ok(());
        };
        let Some(mut held) = receipts.take(id, &self.agent)? else {
            return Ok(());
        };
        let mut reply = match held.reply.take() {
            Some(reply) => reply,
            None => {
                let answered = match self.parts(&inbound).await {
                    Ok(parts) => {
                        let message = self.message_id(id, &inbound);
                        self.talk(&held.agent, message, &parts).await
                    }
                    Err(error) => Err(error),
                };
                let texts = answered.unwrap_or_else(|e| vec![e.to_string()]);
                Delivery::new(inbound.chat, &texts, false)
            }
        };
        let sent = loop {
            let save = |now: &Delivery| receipts.hold(id, &held, now);
            match self.send(&mut reply, save).await {
                Err(Error::Http(error)) => self.log(error),
                done => break done,
            }
            tokio::time::sleep(RETRY).await;
        };
        if let Err(error @ Error::Receipts(_)) = sent {
            return Err(error);
        }
        receipts.settle(id, held, &reply)?;
        sent
    }
}

pub(crate) async fn refusal(resp: reqwest::Response) -> Error {
    let failed = resp.status().is_server_error();
    let body: Value = resp.json().await.unwrap_or_default();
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

fn events(body: &str) -> Vec<(String, Value)> {
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name));
            let data = serde_json::from_str(field("data: ")?).unwrap_or_default();
            Some((field("event: ")?.to_owned(), data))
        })
        .collect()
}

fn answers(events: &[(String, Value)]) -> Vec<String> {
    events
        .iter()
        .filter_map(|(name, data)| match name.as_str() {
            "assistant.completed" => words(&data["content"]),
            "error" => words(&data["message"]),
            _ => None,
        })
        .collect()
}

fn words(text: &Value) -> Option<String> {
    text.as_str()
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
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
