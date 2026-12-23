// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the screens read. The shared client library plugs in by implementing
//! [`ConversationSource`]; the screens never see a request, a socket or a cache.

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

    /// Ends once the message was taken. Sending the same text again after a failure posts it once.
    fn send(&mut self, conversation: &ConversationId, text: String) -> LocalBoxFuture<'static, Result<(), NotSent>>;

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

    fn send(&mut self, _: &ConversationId, _: String) -> LocalBoxFuture<'static, Result<(), NotSent>> {
        Box::pin(std::future::ready(Err(NotSent(self.0.clone()))))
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

    pub fn send(
        &mut self,
        conversation: &ConversationId,
        text: String,
    ) -> LocalBoxFuture<'static, Result<(), NotSent>> {
        self.source.send(conversation, text)
    }
}
