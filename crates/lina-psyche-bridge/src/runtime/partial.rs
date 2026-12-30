// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the running reply has written so far.
//!
//! A session with a commit seat shows its text only once the whole answer is durable. The owner
//! reads along and can stop a reply, so the text is copied on its way from the model.

use std::sync::{Arc, Mutex};

use psys_outlets::BoxFuture;
use psys_outlets::model::{
    Answering, Diagnostic, Model, ModelError, Piece, Receipt, Request, Wire,
};
use psys_types::Cancel;

#[derive(Default)]
struct Text {
    /// Each attempt of the model starts its text again.
    attempt: u64,
    text: String,
}

/// Clones share the text.
#[derive(Clone, Default)]
pub(super) struct Partial(Arc<Mutex<Text>>);

impl Partial {
    pub fn clear(&self) {
        *self.0.lock().expect("partial text") = Text::default();
    }

    /// The text of the last attempt.
    pub fn last(&self) -> String {
        self.0.lock().expect("partial text").text.clone()
    }

    pub fn copying(&self, model: Arc<dyn Model>, longest: Longest) -> Arc<dyn Model> {
        let text = self.clone();
        Arc::new(Copying {
            model,
            text,
            longest,
        })
    }

    fn change(&self, change: impl FnOnce(&mut Text)) {
        change(&mut self.0.lock().expect("partial text"));
    }
}

/// Hands out what is new, in pieces for the journal.
pub(super) struct Reader {
    partial: Partial,
    attempt: u64,
    read: usize,
    began: bool,
}

impl Reader {
    pub fn new(partial: &Partial) -> Self {
        Self {
            partial: partial.clone(),
            attempt: 0,
            read: 0,
            began: false,
        }
    }

    /// Text of an attempt that broke off stays, since it was shown. The next one stands apart.
    pub fn next(&mut self) -> Option<String> {
        let now = self.partial.0.lock().expect("partial text");
        if now.attempt != self.attempt {
            (self.attempt, self.read) = (now.attempt, 0);
        }
        let new = &now.text[self.read..];
        if new.is_empty() {
            return None;
        }
        let gap = if self.read == 0 && self.began {
            "\n\n"
        } else {
            ""
        };
        let piece = format!("{gap}{new}");
        (self.read, self.began) = (now.text.len(), true);
        Some(piece)
    }
}

/// The longest answer in tokens. A conversation keeps the number it began with.
pub(super) struct Longest {
    pub first: u32,
    pub now: u32,
    /// What the model takes in all, with the question.
    pub context: Option<u64>,
}

struct Copying {
    model: Arc<dyn Model>,
    text: Partial,
    longest: Longest,
}

impl Copying {
    fn limited(&self, request: &Request) -> Result<Request, ModelError> {
        /// Kept free because the size of the question is an estimate.
        const MARGIN: u64 = 4_096;
        let Longest {
            first,
            now,
            context,
        } = self.longest;
        let mut limited = request.clone();
        limited.max_output = now;
        if request.max_output < first {
            // Psyche made it fit.
            limited.max_output = now.min(request.max_output);
        } else if let Some(context) = context.filter(|_| now > first) {
            // Psyche only knows that the first number fits.
            let asked = self.model.wire(request)?.bytes.len() as u64 / 3;
            let room = context.saturating_sub(asked + MARGIN);
            // Few different numbers, because each new one costs the provider's cache.
            while limited.max_output > first && u64::from(limited.max_output) > room {
                limited.max_output = (limited.max_output / 2).max(first);
            }
        }
        Ok(limited)
    }
}

struct Copied<'a> {
    answer: Box<dyn Answering + 'a>,
    text: &'a Partial,
}

impl Answering for Copied<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            let piece = self.answer.next().await;
            if let Some(Ok(Piece::Text(delta))) = &piece {
                self.text.change(|now| now.text.push_str(delta));
            }
            piece
        })
    }
}

impl Model for Copying {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.model.wire(&self.limited(request)?)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        self.model.wire_after(&self.limited(request)?, prior)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.model.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            self.text.change(|now| {
                now.attempt += 1;
                now.text.clear();
            });
            let answer = self.model.send(wire, cancel).await?;
            let text = &self.text;
            Ok(Box::new(Copied { answer, text }) as Box<dyn Answering + 'a>)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_attempt_stands_apart_from_the_text_of_the_first() {
        let partial = Partial::default();
        let mut reader = Reader::new(&partial);
        let begin = |attempt| {
            partial.change(|now| {
                *now = Text {
                    attempt,
                    text: String::new(),
                }
            });
        };
        begin(1);
        assert_eq!(reader.next(), None);
        partial.change(|now| now.text.push_str("안녕"));
        assert_eq!(reader.next().as_deref(), Some("안녕"));
        assert_eq!(reader.next(), None);
        begin(2);
        assert_eq!(reader.next(), None);
        partial.change(|now| now.text.push_str("Hello"));
        partial.change(|now| now.text.push_str(" again"));
        assert_eq!(reader.next().as_deref(), Some("\n\nHello again"));
    }
}
