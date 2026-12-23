//! Messages on their way to a chat. The Bot API takes no id that makes a repeated `sendMessage` safe, so each send is
//! written down before it starts and one whose result never came back is recorded as unknown, never made again.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::RETRY;
use crate::client::{Client, split};
use crate::error::Error;

const CALL: Duration = Duration::from_secs(30);
/// How long after the last word an edit with an unknown result is still expected to reach the chat.
const LATE: Duration = Duration::from_secs(10);
/// Marks words that are not the whole answer yet, so a message left behind never passes for a final one.
const UNFINISHED: &str = " \u{2026}";

/// One message of an answer. What the core never stored, such as an error, has an empty id.
#[derive(Default)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) text: String,
}

impl Message {
    pub(crate) fn new(id: &Value, text: &Value) -> Self {
        let owned = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        Self {
            id: owned(id),
            text: owned(text),
        }
    }
}

impl From<&Error> for Message {
    fn from(error: &Error) -> Self {
        Self {
            id: String::new(),
            text: error.to_string(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Delivery {
    chat: i64,
    silent: bool,
    parts: Vec<String>,
    /// The id of the core's message each part of a reply belongs to. The core streams an answer in another order than
    /// it stores it, so after a restart a place in `parts` alone does not tell what was sent.
    #[serde(default)]
    of: Vec<String>,
    next: usize,
    /// The send of `parts[next]` started and no result of it is known.
    sending: bool,
    /// The parts, counted from 0, that may or may not have reached the chat.
    unknown: Vec<usize>,
    /// The numbers the chat gave the messages of the parts sent so far.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) sent: Vec<i64>,
    /// More parts may follow: the core has not finished its answer.
    #[serde(default)]
    open: bool,
    /// The message in the chat that shows `parts[next]`, or the part after the last while it is being written.
    #[serde(default)]
    shown: Option<i64>,
    /// A message for the part after the last was sent, whether or not its id came back.
    #[serde(default)]
    begun: bool,
    /// An edit of `shown` may still reach the chat after the ones made later.
    #[serde(skip)]
    late: bool,
    /// The words `shown` was last told to show.
    #[serde(skip)]
    words: String,
}

impl Delivery {
    pub(crate) fn new(chat: i64, texts: &[String], silent: bool) -> Self {
        Self {
            chat,
            silent,
            parts: texts
                .iter()
                .flat_map(|text| split(text))
                .map(str::to_owned)
                .collect(),
            of: Vec::new(),
            next: 0,
            sending: false,
            unknown: Vec::new(),
            sent: Vec::new(),
            open: false,
            shown: None,
            begun: false,
            late: false,
            words: String::new(),
        }
    }

    /// A reply the core is still working on.
    pub(crate) fn begin(chat: i64) -> Self {
        Self {
            open: true,
            ..Self::new(chat, &[], false)
        }
    }

    /// As a stopped bridge left it: an edit may have been on its way.
    pub(crate) fn resumed(self) -> Self {
        Self {
            late: self.shown.is_some(),
            ..self
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// One more message of the answer, from where the parts already here end.
    pub(crate) fn push(&mut self, message: &Message) {
        if message.text.trim().is_empty() {
            return;
        }
        let here = match message.id.as_str() {
            "" => 0,
            id => self.of.iter().filter(|of| *of == id).count(),
        };
        for part in split(&message.text).into_iter().skip(here) {
            self.parts.push(part.to_owned());
            self.of.push(message.id.clone());
        }
    }

    /// The whole answer: what was not sent yet follows in the order of `said`.
    pub(crate) fn finish(&mut self, said: &[Message]) {
        self.keep_sent();
        for message in said {
            self.push(message);
        }
        self.open = false;
    }

    /// No answer: `error` follows what was already sent. A message still being written stays, marked as unfinished.
    pub(crate) fn fail(&mut self, error: &Error) {
        self.keep_sent();
        self.shown = None;
        self.push(&Message::from(error));
        self.open = false;
    }

    /// A part whose send has an unknown result counts as sent.
    fn keep_sent(&mut self) {
        let sent = self.next + usize::from(self.sending);
        self.parts.truncate(sent);
        self.of.truncate(sent);
    }

    fn passed(&mut self) {
        self.next += 1;
        self.sending = false;
        self.shown = None;
        self.begun = false;
        self.late = false;
        self.words.clear();
    }

    pub(crate) fn is_uncertain(&self) -> bool {
        !self.unknown.is_empty()
    }

    /// The words of the parts that may or may not have reached the chat.
    pub(crate) fn unknown_parts(&self) -> impl Iterator<Item = &str> {
        self.unknown.iter().map(|&at| self.parts[at].as_str())
    }

    /// What stays on record once nothing is left to send: which parts are unknown, and no words.
    pub(crate) fn finished(&self) -> Self {
        Self {
            parts: Vec::new(),
            of: Vec::new(),
            next: 0,
            sent: Vec::new(),
            ..self.clone()
        }
    }
}

impl Client {
    /// Sends what is left of `delivery`, from where a stopped bridge left it. An error other than one of `save` means
    /// the next part was not sent, so calling again goes on with it.
    pub(crate) async fn send(
        &self,
        delivery: &mut Delivery,
        mut save: impl FnMut(&Delivery) -> Result<(), Error> + Send,
    ) -> Result<(), Error> {
        while delivery.next < delivery.parts.len() {
            if let Some(message) = delivery.shown {
                match self.rewrite(delivery, message).await {
                    Err(Error::Refused { description, .. }) => {
                        // The owner may have deleted it. The part then goes out as a message of its own.
                        self.log(format_args!(
                            "a message can no longer be edited: {description}"
                        ));
                        delivery.shown = None;
                    }
                    Err(error) => return Err(error),
                    Ok(()) => {
                        delivery.passed();
                        save(delivery)?;
                        continue;
                    }
                }
            }
            if delivery.sending {
                delivery.unknown.push(delivery.next);
                delivery.passed();
                self.log("a send has an unknown result and is not repeated");
                continue;
            }
            delivery.sending = true;
            save(delivery)?;
            let mut message =
                json!({"chat_id": delivery.chat, "text": delivery.parts[delivery.next]});
            if delivery.silent {
                message["disable_notification"] = json!(true);
            }
            match self.bot_api_once("sendMessage", &message, CALL).await {
                Ok(sent) => {
                    delivery.sent.extend(sent["message_id"].as_i64());
                    delivery.passed();
                    save(delivery)?;
                }
                // Written down before the wait: a bridge that stops during it makes the send again.
                Err(Error::Flooded(wait)) => {
                    delivery.sending = false;
                    save(delivery)?;
                    tokio::time::sleep(wait).await;
                }
                Err(error) if error.had_no_effect() => {
                    delivery.sending = false;
                    save(delivery)?;
                    return Err(error);
                }
                Err(error) => self.log(&error),
            }
        }
        Ok(())
    }
    /// Puts the final words of the part in its message. An edit can be made again safely, unlike a send, and is made
    /// again after `LATE` when an earlier one may still arrive on top of it.
    async fn rewrite(&self, delivery: &mut Delivery, message: i64) -> Result<(), Error> {
        let mut waited = false;
        loop {
            let text = &delivery.parts[delivery.next];
            match self.edit(delivery.chat, message, text).await {
                Ok(changed) if delivery.late && (changed || !waited) => {
                    tokio::time::sleep(LATE).await;
                    waited = true;
                }
                Ok(_) => return Ok(()),
                Err(error @ Error::Refused { .. }) => return Err(error),
                Err(error) => {
                    self.log(&error);
                    (delivery.late, waited) = (true, false);
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    }

    /// Shows what the core has written so far of the part after the last. It is only a preview: nothing here fails
    /// the reply, and the final words replace it.
    pub(crate) async fn preview(
        &self,
        delivery: &mut Delivery,
        written: &str,
        mut save: impl FnMut(&Delivery) -> Result<(), Error> + Send,
    ) -> Result<(), Error> {
        let mut words = split(written)[0].trim_end().to_owned();
        if delivery.late || delivery.next < delivery.parts.len() || words.trim().is_empty() {
            return Ok(());
        }
        words.push_str(UNFINISHED);
        if words == delivery.words || split(&words).len() > 1 {
            return Ok(());
        }
        delivery.words.clone_from(&words);
        if let Some(message) = delivery.shown {
            match self.edit(delivery.chat, message, &words).await {
                Err(error) if !error.had_no_effect() => {
                    self.log(&error);
                    delivery.late = true;
                }
                Err(error) => self.log(&error),
                Ok(_) => {}
            }
            return Ok(());
        }
        if delivery.begun {
            return Ok(());
        }
        // Written down first: without its id this message cannot be edited, and a second one would repeat it.
        delivery.begun = true;
        save(delivery)?;
        let message = json!({"chat_id": delivery.chat, "text": words});
        match self.bot_api("sendMessage", message, CALL).await {
            Ok(sent) => {
                delivery.shown = sent["message_id"].as_i64();
                save(delivery)?;
            }
            Err(error) => self.log(&error),
        }
        Ok(())
    }

    /// Whether the message showed other words before.
    async fn edit(&self, chat: i64, message: i64, text: &str) -> Result<bool, Error> {
        let body = json!({"chat_id": chat, "message_id": message, "text": text});
        match self.bot_api("editMessageText", body, CALL).await {
            Ok(_) => Ok(true),
            Err(Error::Refused { description, .. })
                if description.contains("message is not modified") =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, text: &str) -> Message {
        Message::new(&json!(id), &json!(text))
    }

    #[test]
    fn what_was_sent_is_neither_repeated_nor_taken_for_another_message() {
        let mut reply = Delivery::begin(1);
        reply.push(&message("report", "Read the plan."));
        reply.push(&message("first", "I wrote the plan."));
        // The first send worked, and the second was under way when the bridge stopped.
        reply.passed();
        reply.sending = true;

        reply.finish(&[
            message("first", "I wrote the plan."),
            message("report", "Read the plan."),
            message("last", "Tell me when you have read it."),
        ]);
        let last = "Tell me when you have read it.";
        assert_eq!(reply.parts, ["Read the plan.", "I wrote the plan.", last]);
        assert_eq!((reply.next, reply.sending), (1, true));
    }
}
