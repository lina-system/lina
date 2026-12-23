use std::time::Duration;

use serde_json::{Value, json};

use crate::Config;
use crate::error::Error;
use crate::files::{Body, Fetched};
use crate::inbound::{Inbound, Origin};
use crate::receipts::Receipts;

const MAX_MESSAGE_UTF16: usize = 4096;

pub(crate) struct Client {
    pub(crate) http: reqwest::Client,
    /// `<bot api>/bot<token>`; never printed.
    pub(crate) bot: String,
    /// `<bot api>/file/bot<token>`; never printed.
    pub(crate) files: String,
    pub(crate) app_token: String,
    pub(crate) config: Config,
}

impl Client {
    pub(crate) async fn bot_api(
        &self,
        method: &'static str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        loop {
            let resp = self
                .http
                .post(format!("{}/{method}", self.bot))
                .json(&body)
                .timeout(timeout)
                .send()
                .await
                .map_err(Error::http)?;
            let mut reply: Value = resp.json().await.map_err(Error::http)?;
            if reply["ok"].as_bool() == Some(true) && !reply["result"].is_null() {
                return Ok(reply["result"].take());
            }
            // Retry flood-controlled calls after `retry_after` so no reply part is lost.
            if let Some(secs) = reply["parameters"]["retry_after"].as_u64() {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                continue;
            }
            return Err(Error::Refused {
                method,
                description: reply["description"].as_str().unwrap_or_default().to_owned(),
            });
        }
    }

    pub(crate) fn core_post(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/{route}", self.config.core))
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
    }

    pub(crate) fn core_get(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/{route}", self.config.core))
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

    async fn replies(&self, inbound: &Inbound) -> Result<Vec<String>, Error> {
        self.talk(&self.parts(inbound).await?).await
    }

    async fn talk(&self, parts: &[Value]) -> Result<Vec<String>, Error> {
        let resp = self
            .core_post(&format!("agents/{}/talk", self.config.agent))
            .json(&json!({"parts": parts}))
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        Ok(answers(&resp.text().await.map_err(Error::http)?))
    }

    pub(crate) async fn take(&self, receipts: &mut Receipts, update: &Value) -> Result<(), Error> {
        let Some(id) = update["update_id"].as_i64() else {
            return Ok(());
        };
        let msg = &update["message"];
        if msg["from"]["id"].as_i64() != Some(self.config.owner) {
            return Ok(());
        }
        let Some(inbound) = Inbound::from_message(msg) else {
            return Ok(());
        };
        if !receipts.take(id)? {
            return Ok(());
        }
        let replies = self
            .replies(&inbound)
            .await
            .unwrap_or_else(|e| vec![e.to_string()]);
        for reply in replies {
            for part in split(&reply) {
                let body = json!({"chat_id": inbound.chat, "text": part});
                self.bot_api("sendMessage", body, Duration::from_secs(30))
                    .await?;
            }
        }
        Ok(())
    }
}

pub(crate) async fn refusal(resp: reqwest::Response) -> Error {
    let body: Value = resp.json().await.unwrap_or_default();
    let msg = body["error"]["message"]
        .as_str()
        .unwrap_or("no reason given");
    Error::Core(msg.to_owned())
}

fn answers(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name));
            let key = match field("event: ")? {
                "assistant.completed" => "content",
                "error" => "message",
                _ => return None,
            };
            let data: Value = serde_json::from_str(field("data: ")?).unwrap_or_default();
            data[key]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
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
