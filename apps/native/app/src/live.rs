// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The source of a paired device: a [`Session`] of the shared client library, seen the way the screens
//! read. The list shows the chat with each agent.

use std::{io, rc::Rc, sync::Arc};

use futures::{
    StreamExt,
    future::LocalBoxFuture,
    stream::{self, LocalBoxStream},
};
use gpui::SharedString;
use jiff::{Timestamp, Zoned, tz::TimeZone};
use lina_native_client::{
    Accepted, AgentId, Api, ApiError, Cache, Connection, ConversationKey, Delivery, LoadStatus, OutgoingMessage, Role,
    Session, Timing,
};
use tokio::runtime::{Builder, Runtime};

use crate::source::{
    Author, Conversation, ConversationId, ConversationSource, Message, MessageId, NotSent, Outgoing, Sent, Taken,
};

pub struct LiveSource {
    session: Arc<Session>,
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
            _runtime: runtime,
        })
    }
}

impl ConversationSource for LiveSource {
    fn notice(&self) -> Option<SharedString> {
        let text = self.session.read(|state| match state.connection() {
            // The cache is on screen before the core has taken the token.
            Connection::Connecting if !state.agents().is_empty() => Some("최신 내용을 불러오는 중입니다."),
            Connection::Connecting => Some("LINA에 연결하는 중입니다."),
            Connection::Offline => Some("LINA에 연결할 수 없습니다. 보이는 내용이 최신이 아닐 수 있습니다."),
            Connection::Refused => Some("이 기기의 연결이 해제되었습니다. 다시 연결해 주세요."),
            Connection::Online => {
                let shown = [
                    Some(state.agents_status()),
                    state.conversation().map(|open| open.status()),
                ];
                if shown.iter().any(|status| matches!(status, Some(LoadStatus::Failed(_)))) {
                    Some("일부 내용을 불러오지 못했습니다.")
                } else if shown.contains(&Some(LoadStatus::Outdated)) {
                    Some("내용을 다시 불러오는 중입니다. 보이는 내용이 최신이 아닐 수 있습니다.")
                } else {
                    None
                }
            }
        });
        text.map(Into::into)
    }

    fn removed(&self) -> bool {
        self.session.read(|state| state.connection() == Connection::Refused)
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

    fn opened(&self) -> Option<ConversationId> {
        self.session.read(|state| match state.conversation()?.key() {
            ConversationKey::Agent(agent) => Some(ConversationId(agent.as_str().to_owned().into())),
            ConversationKey::Item(_) => None,
        })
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

    fn compose(&self, conversation: &ConversationId, text: String) -> Outgoing {
        let message = OutgoingMessage::new(text.as_str());
        let id = message.id_in_history(&AgentId::new(conversation.0.as_ref()));
        let shown_id = MessageId(id.as_str().to_owned().into());
        let (session, to) = (Arc::clone(&self.session), key(conversation));
        let post = Rc::new({
            let (session, to) = (Arc::clone(&session), to.clone());
            move || -> Sent {
                // Sent here and not when the future is first polled, so `all_sent` counts it from now on.
                let sent = session.send(to.clone(), message.clone());
                Box::pin(async move { sent.await.map(taken).map_err(not_sent) })
            }
        });
        let arrived = Rc::new(move || -> LocalBoxFuture<'static, bool> {
            let (to, id) = (to.clone(), id.clone());
            let session = Arc::clone(&session);
            // Without an answer the message stays marked, and sending it again is safe.
            Box::pin(async move {
                let held = session.call(async move |api| api.holds(&to, &id).await);
                held.await.unwrap_or(false)
            })
        });
        Outgoing {
            id: shown_id,
            text: text.into(),
            post,
            arrived,
        }
    }

    fn all_sent(&self) -> LocalBoxFuture<'static, ()> {
        Box::pin(self.session.all_sent())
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

fn taken(accepted: Accepted) -> Taken {
    match accepted.delivery {
        None | Some(Delivery::Steered | Delivery::Queued) => Taken::InHistory,
        // The core also calls a repeat of a routed message a duplicate.
        Some(Delivery::Routed | Delivery::Duplicate | Delivery::Other) => Taken::Elsewhere,
    }
}

fn not_sent(error: ApiError) -> NotSent {
    let reason = match error {
        ApiError::Unauthorized => "이 기기의 연결이 해제되어 보내지 못했습니다.",
        ApiError::Refused { code, .. } if !code.is_empty() => "LINA가 이 메시지를 받지 않았습니다.",
        ApiError::GivenUp => "LINA가 이 메시지를 처리하지 않고 멈췄습니다.",
        // Something in front of the core refused, and the core may have the message.
        ApiError::Refused { .. } | ApiError::Unreachable(_) | ApiError::Contract(_) => return NotSent::Unanswered,
    };
    NotSent::Refused(reason.into())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_by_the_core_says_that_it_does_not_have_the_message() {
        let refused = |code: &str| {
            not_sent(ApiError::Refused {
                status: 502,
                code: code.into(),
                message: String::new(),
            })
        };
        assert!(matches!(refused("goal_unavailable"), NotSent::Refused(_)));
        assert_eq!(refused(""), NotSent::Unanswered, "a proxy in front of it");
    }
}
