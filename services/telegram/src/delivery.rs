//! Messages on their way to a chat. The Bot API takes no id that makes a repeated `sendMessage` safe, so each send is
//! written down before it starts and one whose result never came back is recorded as unknown, never made again.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::RETRY;
use crate::client::{Client, split};
use crate::error::Error;

const CALL: Duration = Duration::from_secs(30);
/// How long after the last word an edit with an unknown result is still expected to reach the chat.
const LATE: Duration = Duration::from_secs(10);
/// Marks words that are not the whole answer yet, so a message left behind never passes for a final one.
const UNFINISHED: &str = " \u{2026}";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Delivery {
    chat: i64,
    silent: bool,
    parts: Vec<String>,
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

    /// One more message of an answer that goes on.
    pub(crate) fn push(&mut self, text: &str) {
        self.parts
            .extend(split(text).into_iter().map(str::to_owned));
    }

    /// All the messages of the answer, those already sent among them.
    pub(crate) fn finish(&mut self, texts: &[String]) {
        self.parts.clear();
        for text in texts {
            self.push(text);
        }
        self.next = self.next.min(self.parts.len());
        self.open = false;
    }

    /// No answer: `error` follows what was already sent.
    pub(crate) fn fail(&mut self, error: &Error) {
        self.parts.truncate(self.next);
        self.push(&error.to_string());
        self.open = false;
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

    /// What stays on record once nothing is left to send: which parts are unknown, and no words.
    pub(crate) fn finished(&self) -> Self {
        Self {
            parts: Vec::new(),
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
