//! Messages on their way to a chat. The Bot API takes no id that makes a repeated `sendMessage` safe, so each send is
//! written down before it starts and one whose result never came back is recorded as unknown, never made again.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::client::{Client, split};
use crate::error::Error;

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
        }
    }

    pub(crate) fn is_uncertain(&self) -> bool {
        !self.unknown.is_empty()
    }

    /// What stays on record once nothing is left to send: which parts are unknown, and no words.
    pub(crate) fn finished(&self) -> Self {
        Self {
            parts: Vec::new(),
            next: 0,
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
            if delivery.sending {
                delivery.unknown.push(delivery.next);
                delivery.next += 1;
                delivery.sending = false;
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
            match self
                .bot_api_once("sendMessage", &message, Duration::from_secs(30))
                .await
            {
                Ok(_) => {
                    delivery.next += 1;
                    delivery.sending = false;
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
}
