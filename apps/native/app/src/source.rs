// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the screens read. The shared client library plugs in by implementing
//! [`ConversationSource`]; the screens never see a request, a socket or a cache.

use std::rc::Rc;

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

/// Why a message was not sent, in words for the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotSent(pub SharedString);

/// Ends once the message was taken.
pub type Sent = LocalBoxFuture<'static, Result<(), NotSent>>;

/// One message of the owner. Posting it again after a failure never adds a second one, while the same
/// words composed again are another message.
#[derive(Clone)]
pub struct Outgoing {
    /// The id the history gives it.
    pub id: MessageId,
    pub text: SharedString,
    pub post: Rc<dyn Fn() -> Sent>,
}

pub trait ConversationSource {
    /// What the owner must know about everything shown, such as a core that does not answer.
    fn notice(&self) -> Option<SharedString>;

    /// The conversations in the order the list shows them.
    fn conversations(&self) -> Vec<Conversation>;

    /// Names the conversation on screen. A source may keep only this one up to date.
    fn open(&mut self, conversation: &ConversationId);

    /// The messages of a conversation, oldest first. `None` while the source does not hold them: what
    /// is on screen stays.
    fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>>;

    /// Makes a message to a conversation. Nothing is sent before it is posted.
    fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing;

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
        let reason = NotSent(self.0.clone());
        Outgoing {
            id: MessageId(SharedString::default()),
            text: text.into(),
            post: Rc::new(move || Box::pin(std::future::ready(Err(reason.clone())))),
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

    pub fn open(&mut self, conversation: &ConversationId) {
        self.source.open(conversation);
    }

    pub fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>> {
        self.source.messages(conversation)
    }

    pub fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing {
        self.source.compose(conversation, text)
    }
}
