// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the screens read. The shared client library plugs in by implementing
//! [`ConversationSource`]; the screens never see a request, a socket or a cache.

use std::{future::ready, rc::Rc};

use futures::{StreamExt, future::LocalBoxFuture, stream, stream::LocalBoxStream};
use gpui::{Context, SharedString, Task};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConversationId(pub SharedString);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageId(pub SharedString);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: ConversationId,
    pub agent: SharedString,
    pub preview: SharedString,
    pub time: SharedString,
}

impl AsRef<MessageId> for Message {
    fn as_ref(&self) -> &MessageId {
        &self.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Author {
    Owner,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    pub author: Author,
    pub text: SharedString,
    pub time: SharedString,
}

/// Where a message is that the core took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// In the history, which shows it now or with its next read.
    InHistory,
    /// Somewhere else, such as a new to-do. The history may never show it.
    Elsewhere,
}

/// Why a message was not taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// Nobody answered, so the core may have it all the same.
    Unanswered,
    /// The core does not have it and says so. The reason is in words for the owner.
    Refused(SharedString),
}

/// Ends once the message was answered, or after a limited time without an answer.
pub type Sent = LocalBoxFuture<'static, Result<Taken, NotSent>>;

/// One message of the owner. Posting it again after a failure never adds a second one, while the same
/// words composed again are another message.
#[derive(Clone)]
pub struct Outgoing {
    /// The id the history gives it.
    pub id: MessageId,
    pub text: SharedString,
    pub post: Rc<dyn Fn() -> Sent>,
    /// Asks whether the history holds it, also further back than the messages held here.
    pub arrived: Rc<dyn Fn() -> LocalBoxFuture<'static, bool>>,
}

pub trait ConversationSource {
    /// What the owner must know about everything shown, such as a core that does not answer.
    fn notice(&self) -> Option<SharedString>;

    /// Whether this device was removed, so nothing of the owner's may stay on it.
    fn removed(&self) -> bool {
        false
    }

    /// The conversations in the order the list shows them.
    fn conversations(&self) -> Vec<Conversation>;

    /// Names the conversation on screen. A source may keep only this one up to date.
    fn open(&mut self, conversation: &ConversationId);

    /// The conversation that is open. At the start this is the one kept from the last time, if there is one.
    fn opened(&self) -> Option<ConversationId> {
        None
    }

    /// The messages of a conversation, oldest first. `None` while the source does not hold them: what
    /// is on screen stays.
    fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>>;

    /// Makes a message to a conversation. Nothing is sent before it is posted.
    fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing;

    /// Ends once no posted message is on its way.
    fn all_sent(&self) -> LocalBoxFuture<'static, ()> {
        Box::pin(ready(()))
    }

    /// Yields each time something above changed. The screens take it once and then read again.
    fn changes(&mut self) -> LocalBoxStream<'static, ()>;
}

/// Holds nothing and says why. A start without a core never falls back to invented data.
pub struct NoSource(pub SharedString);

impl ConversationSource for NoSource {
    fn notice(&self) -> Option<SharedString> {
        Some(self.0.clone())
    }

    fn conversations(&self) -> Vec<Conversation> {
        Vec::new()
    }

    fn open(&mut self, _: &ConversationId) {}

    fn messages(&self, _: &ConversationId) -> Option<Vec<Message>> {
        None
    }

    fn compose(&self, _: &ConversationId, text: String) -> Outgoing {
        let refused = NotSent::Refused(self.0.clone());
        Outgoing {
            id: MessageId(SharedString::default()),
            text: text.into(),
            post: Rc::new(move || Box::pin(ready(Err(refused.clone())))),
            arrived: Rc::new(|| Box::pin(ready(false))),
        }
    }

    fn changes(&mut self) -> LocalBoxStream<'static, ()> {
        stream::pending().boxed_local()
    }
}

/// The source as an entity: its observers run after every change.
pub struct Feed {
    source: Box<dyn ConversationSource>,
    _changes: Task<()>,
}

impl Feed {
    pub fn new(mut source: Box<dyn ConversationSource>, cx: &mut Context<Self>) -> Self {
        let mut changes = source.changes();
        let _changes = cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self { source, _changes }
    }

    pub fn conversations(&self) -> Vec<Conversation> {
        self.source.conversations()
    }

    pub fn notice(&self) -> Option<SharedString> {
        self.source.notice()
    }

    pub fn removed(&self) -> bool {
        self.source.removed()
    }

    pub fn open(&mut self, conversation: &ConversationId) {
        self.source.open(conversation);
    }

    pub fn opened(&self) -> Option<ConversationId> {
        self.source.opened()
    }

    pub fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>> {
        self.source.messages(conversation)
    }

    pub fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing {
        self.source.compose(conversation, text)
    }

    pub fn all_sent(&self) -> LocalBoxFuture<'static, ()> {
        self.source.all_sent()
    }
}
