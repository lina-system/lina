// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The source of a paired device: a [`Session`] of the shared client library, seen the way the screens
//! read. The list shows the chat with each agent.

use std::{cell::RefCell, collections::HashMap, io, rc::Rc, sync::Arc};

use futures::{StreamExt, future::LocalBoxFuture, stream, stream::LocalBoxStream};
use gpui::SharedString;
use jiff::{Timestamp, Zoned, tz::TimeZone};
use lina_native_client::{
    AgentId, Api, ApiError, Cache, ClientState, Connection, ConversationKey, LoadStatus, OutgoingMessage, Role,
    Session, Timing,
};
use tokio::runtime::{Builder, Runtime};

use crate::source::{Author, Conversation, ConversationId, ConversationSource, Message, MessageId, NotSent};

type Unsent = Rc<RefCell<HashMap<(ConversationId, String), OutgoingMessage>>>;

pub struct LiveSource {
    session: Arc<Session>,
    /// Messages that failed. The core takes one with the same id only once, so trying again cannot
    /// post twice even when the first try did arrive.
    unsent: Unsent,
    /// Runs the session. The screens stay on GPUI's own executor.
    _runtime: Runtime,
}

impl LiveSource {
    /// Starts to follow the core. Fails only when the system gives no thread.
    pub fn start(api: Api, cache: Option<Cache>, timing: Timing) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        let session = Session::start(runtime.handle(), api, cache, timing);
        Ok(Self {
            session: Arc::new(session),
            unsent: Unsent::default(),
            _runtime: runtime,
        })
    }
}

impl ConversationSource for LiveSource {
    fn notice(&self) -> Option<SharedString> {
        let text = self.session.read(|state| match state.connection() {
            Connection::Connecting => Some("LINA에 연결하는 중입니다."),
            Connection::Offline => Some("LINA에 연결할 수 없습니다. 보이는 내용이 최신이 아닐 수 있습니다."),
            Connection::Refused => Some("이 기기의 연결이 해제되었습니다. 다시 연결해 주세요."),
            Connection::Online => some_read_failed(state).then_some("일부 내용을 불러오지 못했습니다."),
        });
        text.map(Into::into)
    }

    fn conversations(&self) -> Vec<Conversation> {
        let now = Zoned::now();
        self.session.read(|state| {
            let agents = state.agents().iter();
            agents
                .map(|agent| Conversation {
                    id: ConversationId(agent.id.as_str().to_owned().into()),
                    agent: agent.name.clone().into(),
                    preview: agent.specialty.clone().into(),
                    time: clock(agent.last_message_at, &now),
                })
                .collect()
        })
    }

    fn open(&mut self, conversation: &ConversationId) {
        self.session.open_conversation(key(conversation));
    }

    fn messages(&self, conversation: &ConversationId) -> Option<Vec<Message>> {
        let now = Zoned::now();
        self.session.read(|state| {
            let open = state.conversation().filter(|open| *open.key() == key(conversation))?;
            let held = open.messages().iter().map(|message| Message {
                id: MessageId(message.id.as_str().to_owned().into()),
                author: match message.role {
                    Role::User => Author::Owner,
                    Role::Assistant | Role::Clarify | Role::Approval | Role::Other => Author::Agent,
                },
                text: message.shown_text().to_owned().into(),
                time: clock(message.timestamp, &now),
            });
            let being_written = open.partial_replies().iter().map(|reply| Message {
                id: MessageId(reply.id.clone().into()),
                author: Author::Agent,
                text: reply.content.clone().into(),
                time: SharedString::default(),
            });
            let messages: Vec<_> = held.chain(being_written).collect();
            (open.status() == LoadStatus::Ready || !messages.is_empty()).then_some(messages)
        })
    }

    fn send(&mut self, conversation: &ConversationId, text: String) -> LocalBoxFuture<'static, Result<(), NotSent>> {
        let session = Arc::clone(&self.session);
        let unsent = Rc::clone(&self.unsent);
        let to = key(conversation);
        let sent = (conversation.clone(), text);
        Box::pin(async move {
            let tried = unsent.borrow_mut().remove(&sent);
            let message = tried.unwrap_or_else(|| OutgoingMessage::new(sent.1.as_str()));
            let Err(error) = session.send(to, message.clone()).await else {
                return Ok(());
            };
            unsent.borrow_mut().insert(sent, message);
            Err(NotSent(reason(&error).into()))
        })
    }

    fn changes(&mut self) -> LocalBoxStream<'static, ()> {
        stream::unfold(Arc::clone(&self.session), |session| async move {
            session.changed().await;
            session.drain_changes(usize::MAX);
            Some(((), session))
        })
        .boxed_local()
    }
}

fn key(conversation: &ConversationId) -> ConversationKey {
    ConversationKey::Agent(AgentId::new(conversation.0.as_ref()))
}

fn some_read_failed(state: &ClientState) -> bool {
    let conversation = state.conversation().map(|open| open.status());
    [Some(state.agents_status()), conversation]
        .iter()
        .any(|status| matches!(status, Some(LoadStatus::Failed(_))))
}

fn reason(error: &ApiError) -> &'static str {
    match error {
        ApiError::Unauthorized => "이 기기의 연결이 해제되어 보내지 못했습니다.",
        ApiError::Unreachable(_) => "LINA가 응답하지 않아 보냈는지 확인하지 못했습니다.",
        ApiError::Refused { .. } => "LINA가 이 메시지를 받지 않았습니다.",
        ApiError::Contract(_) => "LINA의 답을 읽지 못해 보냈는지 확인하지 못했습니다.",
    }
}

/// The time of day in this device's time zone, and the day too when it is not today's.
fn clock(seconds: Option<f64>, now: &Zoned) -> SharedString {
    let time = seconds.and_then(|seconds| Timestamp::from_second(seconds as i64).ok());
    let Some(time) = time.map(|time| time.to_zoned(TimeZone::system())) else {
        return SharedString::default();
    };
    let format = if time.date() == now.date() {
        "%H:%M"
    } else {
        "%-m월 %-d일 %H:%M"
    };
    time.strftime(format).to_string().into()
}
