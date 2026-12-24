// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An in-memory source with invented data, for tests and captures only.

use std::{cell::RefCell, future::ready, rc::Rc};

#[cfg(test)]
use futures::{
    FutureExt,
    channel::oneshot,
    future::{LocalBoxFuture, Shared, join_all},
};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    stream::LocalBoxStream,
};
use gpui::SharedString;

#[cfg(test)]
use crate::source::NotSent;

use crate::source::{
    Author, Conversation, ConversationId, ConversationSource, Message, MessageId, Outgoing, Sent, Taken,
};

/// A message that was posted and waits for the test to answer it.
#[cfg(test)]
pub struct Posted {
    pub id: MessageId,
    pub text: SharedString,
    pub answer: oneshot::Sender<Result<Taken, NotSent>>,
}

/// Clones share one state, so a test keeps a handle to the source it gave to the screens.
#[derive(Clone)]
pub struct SyntheticSource(Rc<RefCell<State>>);

struct State {
    threads: Vec<Thread>,
    open: Option<ConversationId>,
    /// Conversations whose agent left the list.
    #[cfg(test)]
    away: Vec<Thread>,
    #[cfg(test)]
    removed: bool,
    next_id: usize,
    /// While set, posted messages wait here and nothing takes them.
    #[cfg(test)]
    posted: Option<Vec<Posted>>,
    #[cfg(test)]
    on_their_way: Vec<Shared<Sent>>,
    /// Messages the history holds further back than it was read.
    #[cfg(test)]
    further_back: Vec<MessageId>,
    changed: UnboundedSender<()>,
    changes: Option<UnboundedReceiver<()>>,
}

struct Thread {
    id: ConversationId,
    agent: SharedString,
    messages: Vec<Message>,
}

impl Default for SyntheticSource {
    fn default() -> Self {
        let (changed, changes) = unbounded();
        let source = Self(Rc::new(RefCell::new(State {
            threads: Vec::new(),
            open: None,
            #[cfg(test)]
            away: Vec::new(),
            #[cfg(test)]
            removed: false,
            next_id: 0,
            #[cfg(test)]
            posted: None,
            #[cfg(test)]
            on_their_way: Vec::new(),
            #[cfg(test)]
            further_back: Vec::new(),
            changed,
            changes: Some(changes),
        })));
        for (id, agent, lines) in [
            ("garden", "Mori", GARDEN),
            ("library", "Sol", LIBRARY),
            ("trip", "Nabi", TRIP),
        ] {
            let id = source.add_conversation(id, agent);
            for (author, text) in lines {
                source.receive(&id, *author, *text);
            }
        }
        source
    }
}

impl SyntheticSource {
    pub fn add_conversation(&self, id: &'static str, agent: &'static str) -> ConversationId {
        let id = ConversationId(id.into());
        self.0.borrow_mut().threads.push(Thread {
            id: id.clone(),
            agent: agent.into(),
            messages: Vec::new(),
        });
        id
    }

    /// An agent that sorts before the ones held.
    #[cfg(test)]
    pub fn add_first(&self, id: &'static str, agent: &'static str) {
        self.add_conversation(id, agent);
        let mut state = self.0.borrow_mut();
        state.threads.rotate_right(1);
        state.changed.unbounded_send(()).ok();
    }

    /// What a source shows once this device was removed.
    #[cfg(test)]
    pub fn forget_all(&self) {
        let mut state = self.0.borrow_mut();
        state.threads.clear();
        state.removed = true;
        state.changed.unbounded_send(()).ok();
    }

    /// The agents leave the list, or return to it.
    #[cfg(test)]
    pub fn swap_away(&self) {
        let State {
            threads, away, changed, ..
        } = &mut *self.0.borrow_mut();
        std::mem::swap(threads, away);
        changed.unbounded_send(()).ok();
    }

    /// From now on a posted message waits until the test answers it.
    #[cfg(test)]
    pub fn hold_posts(&self) {
        self.0.borrow_mut().posted = Some(Vec::new());
    }

    /// The messages posted since the last call.
    #[cfg(test)]
    pub fn take_posted(&self) -> Vec<Posted> {
        self.0.borrow_mut().posted.replace(Vec::new()).expect("posts are held")
    }

    /// The history gets a message the owner sent.
    pub fn take(&self, conversation: &ConversationId, id: MessageId, text: SharedString) {
        self.edit(conversation, |messages, message| {
            messages.push(Message {
                id,
                ..message(Author::Owner, text)
            });
        });
    }

    fn post(&self, conversation: &ConversationId, id: MessageId, text: SharedString) -> Sent {
        #[cfg(test)]
        if let State {
            posted: Some(posted),
            on_their_way,
            ..
        } = &mut *self.0.borrow_mut()
        {
            let (answer, answered) = oneshot::channel();
            posted.push(Posted { id, text, answer });
            let sent: Sent = Box::pin(async { answered.await.expect("the test answers") });
            let sent = sent.shared();
            on_their_way.push(sent.clone());
            return Box::pin(sent);
        }
        self.take(conversation, id, text);
        Box::pin(ready(Ok(Taken::InHistory)))
    }

    /// A live update: one new message at the end.
    pub fn receive(&self, conversation: &ConversationId, author: Author, text: impl Into<SharedString>) {
        self.edit(conversation, |messages, message| {
            messages.push(message(author, text.into()))
        });
    }

    /// History loaded above the messages already held.
    #[cfg(test)]
    pub fn load_older(&self, conversation: &ConversationId, count: usize) {
        self.edit(conversation, |messages, message| {
            let older: Vec<_> = (0..count)
                .map(|n| message(Author::Agent, format!("Older note {n}").into()))
                .collect();
            messages.splice(0..0, older);
        });
    }

    /// One of the messages held goes.
    #[cfg(test)]
    pub fn forget(&self, conversation: &ConversationId, row: usize) {
        self.edit(conversation, |messages, _| {
            messages.remove(row);
        });
    }

    /// A reply that is still being written: its last message grows.
    #[cfg(test)]
    pub fn extend_last(&self, conversation: &ConversationId, more: &str) {
        self.edit(conversation, |messages, _| {
            let last = messages.last_mut().expect("a message to extend");
            last.text = format!("{}{more}", last.text).into();
        });
    }

    /// Puts other messages in place of the ones held, as after a gap larger than a page.
    #[cfg(test)]
    pub fn jump(&self, conversation: &ConversationId, texts: &[&'static str]) {
        self.edit(conversation, |messages, message| {
            messages.clear();
            messages.extend(texts.iter().map(|&text| message(Author::Agent, text.into())));
        });
    }

    /// The history holds this message, but further back than it was read.
    #[cfg(test)]
    pub fn hold_further_back(&self, id: MessageId) {
        self.0.borrow_mut().further_back.push(id);
    }

    fn edit(
        &self,
        conversation: &ConversationId,
        edit: impl FnOnce(&mut Vec<Message>, &mut dyn FnMut(Author, SharedString) -> Message),
    ) {
        let State {
            threads,
            next_id,
            changed,
            ..
        } = &mut *self.0.borrow_mut();
        let thread = threads
            .iter_mut()
            .find(|thread| thread.id == *conversation)
            .expect("a conversation of this source");
        edit(&mut thread.messages, &mut |author, text| {
            *next_id += 1;
            let minutes = 9 * 60 + *next_id;
            Message {
                id: MessageId(format!("m{next_id}").into()),
                author,
                text,
                time: format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60).into(),
            }
        });
        // Nobody listens once the screens are gone.
        changed.unbounded_send(()).ok();
    }
}

impl ConversationSource for SyntheticSource {
    fn notice(&self) -> Option<SharedString> {
        None
    }

    #[cfg(test)]
    fn removed(&self) -> bool {
        self.0.borrow().removed
    }

    fn conversations(&self) -> Vec<Conversation> {
        let state = self.0.borrow();
        state
            .threads
            .iter()
            .map(|thread| {
                let last = thread.messages.last();
                Conversation {
                    id: thread.id.clone(),
                    agent: thread.agent.clone(),
                    preview: last.map(|message| message.text.clone()).unwrap_or_default(),
                    time: last.map(|message| message.time.clone()).unwrap_or_default(),
                }
            })
            .collect()
    }

    fn open(&mut self, conversation: &ConversationId) {
        self.0.borrow_mut().open = Some(conversation.clone());
    }

    fn opened(&self) -> Option<ConversationId> {
        self.0.borrow().open.clone()
    }

    fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>> {
        let state = self.0.borrow();
        let thread = state.threads.iter().find(|thread| thread.id == *conversation);
        thread.map(|thread| thread.messages.clone())
    }

    fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing {
        let next_id = &mut self.0.borrow_mut().next_id;
        *next_id += 1;
        let id = MessageId(format!("sent{next_id}").into());
        let text = SharedString::from(text);
        let (source, conversation) = (self.clone(), conversation.clone());
        Outgoing {
            id: id.clone(),
            text: text.clone(),
            #[cfg(test)]
            arrived: Rc::new({
                let (source, id) = (source.clone(), id.clone());
                move || Box::pin(ready(source.0.borrow().further_back.contains(&id)))
            }),
            #[cfg(not(test))]
            arrived: Rc::new(|| Box::pin(ready(false))),
            post: Rc::new(move || source.post(&conversation, id.clone(), text.clone())),
        }
    }

    #[cfg(test)]
    fn all_sent(&self) -> LocalBoxFuture<'static, ()> {
        let sent = join_all(self.0.borrow().on_their_way.clone());
        Box::pin(sent.map(|_| ()))
    }

    fn changes(&mut self) -> LocalBoxStream<'static, ()> {
        let changes = self.0.borrow_mut().changes.take();
        changes.expect("the changes are taken once").boxed_local()
    }
}

const GARDEN: &[(Author, &str)] = &[
    (Author::Owner, "안녕하세요, 옥상 텃밭 계획을 정리해 주세요."),
    (
        Author::Agent,
        "안녕하세요. 상자 여섯 개를 기준으로 나눴습니다. 햇빛이 오래 드는 남쪽 두 칸에는 토마토와 고추를, 그늘이 지는 북쪽에는 상추와 시금치를 두는 편이 좋습니다.",
    ),
    (Author::Agent, "물은 아침에 한 번 줍니다. 비가 온 다음 날은 건너뜁니다."),
    (Author::Owner, "허브도 한 칸 넣을 수 있을까요?"),
    (
        Author::Agent,
        "네. 동쪽 칸에 바질과 로즈마리를 넣고 시금치를 한 줄 줄였습니다.",
    ),
    (Author::Owner, "좋아요. 흙은 얼마나 필요한가요?"),
    (
        Author::Agent,
        "상자 하나에 40리터씩, 모두 240리터입니다. 배수층으로 쓸 자갈은 따로 30리터를 준비하세요.",
    ),
];

const LIBRARY: &[(Author, &str)] = &[
    (Author::Owner, "Which shelves still need labels?"),
    (
        Author::Agent,
        "Shelves 4, 7 and 12. The labels for 4 and 7 are printed; 12 waits for its final list of titles.",
    ),
];

const TRIP: &[(Author, &str)] = &[(
    Author::Agent,
    "기차 시간표를 비교했습니다. 오전 9시 출발이 가장 한가합니다.",
)];
