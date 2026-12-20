//! What a running turn has streamed and the store does not hold yet: the engine's `piece` frames carry an answer's
//! text, and its rows are stored only when the engine's `line` for that answer arrives. The history shows this text
//! so that a reload mid-answer finds what was written so far (lina#253). It lives in memory and nothing is written
//! per piece, so a kill of the core loses only text that was never stored.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

struct Bubble {
    /// The engine's id of the answer that said it, by which its line drops it.
    answer: String,
    uid: String,
    text: String,
}

#[derive(Default)]
pub struct Running {
    pub(crate) recall: crate::memory::recall::Sessions,
    bubbles: Mutex<HashMap<Uuid, Vec<Bubble>>>,
}

impl Running {
    fn bubbles(&self) -> MutexGuard<'_, HashMap<Uuid, Vec<Bubble>>> {
        self.bubbles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn start(&self, conversation: Uuid, answer: &str, uid: String) {
        self.bubbles()
            .entry(conversation)
            .or_default()
            .push(Bubble {
                answer: answer.to_owned(),
                uid,
                text: String::new(),
            });
    }

    pub(crate) fn add(&self, conversation: Uuid, uid: &str, text: &str) {
        if let Some(bubble) = self
            .bubbles()
            .get_mut(&conversation)
            .and_then(|all| all.iter_mut().find(|bubble| bubble.uid == uid))
        {
            bubble.text.push_str(text);
        }
    }

    /// The answer's rows are stored now.
    pub(crate) fn stored(&self, conversation: Uuid, answer: &str) {
        if let Some(all) = self.bubbles().get_mut(&conversation) {
            all.retain(|bubble| bubble.answer != answer);
        }
    }

    pub(crate) fn ended(&self, conversation: Uuid) {
        self.bubbles().remove(&conversation);
    }

    /// The `(uid, text)` of each bubble that has text, in the order they were said.
    pub(crate) fn said(&self, conversation: Uuid) -> Vec<(String, String)> {
        self.bubbles()
            .get(&conversation)
            .into_iter()
            .flatten()
            .filter(|bubble| !bubble.text.is_empty())
            .map(|bubble| (bubble.uid.clone(), bubble.text.clone()))
            .collect()
    }
}
