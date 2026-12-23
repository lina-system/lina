// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An in-memory source with invented data, for tests and captures only.

use std::{cell::RefCell, future::ready, rc::Rc};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    future::LocalBoxFuture,
    stream::LocalBoxStream,
};
use gpui::SharedString;

use crate::source::{Author, Conversation, ConversationId, ConversationSource, Message, MessageId, NotSent};

/// Clones share one state, so a test keeps a handle to the source it gave to the screens.
#[derive(Clone)]
pub struct SyntheticSource(Rc<RefCell<State>>);

struct State {
    threads: Vec<Thread>,
    next_id: usize,
    /// Why sending fails, while it does.
    refusal: Option<SharedString>,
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
            next_id: 0,
            refusal: None,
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

    /// A reply that is still being written: its last message grows.
    #[cfg(test)]
    pub fn extend_last(&self, conversation: &ConversationId, more: &str) {
        self.edit(conversation, |messages, _| {
            let last = messages.last_mut().expect("a message to extend");
            last.text = format!("{}{more}", last.text).into();
        });
    }

    /// Makes sending fail for this reason, or work again.
    #[cfg(test)]
    pub fn refuse(&self, reason: Option<&'static str>) {
        self.0.borrow_mut().refusal = reason.map(Into::into);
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

    fn open(&mut self, _: &ConversationId) {}

    fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>> {
        let state = self.0.borrow();
        let thread = state.threads.iter().find(|thread| thread.id == *conversation);
        thread.map(|thread| thread.messages.clone())
    }

    fn send(&mut self, conversation: &ConversationId, text: String) -> LocalBoxFuture<'static, Result<(), NotSent>> {
        let refusal = self.0.borrow().refusal.clone();
        if refusal.is_none() {
            self.receive(conversation, Author::Owner, text);
        }
        Box::pin(ready(refusal.map_or(Ok(()), |reason| Err(NotSent(reason)))))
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
