// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The core's client API over HTTP: the paths the web app uses for agents, talk, items, pairing and the events ticket.

use std::time::Duration;

use lina_native_state::{AgentList, ConversationKey, Item, ItemId, ItemList, MessageId, TalkPage};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, redirect};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::{Answer, ApiError, ClientName, NewItem, OutgoingMessage, ServerUrl, TalkStream, Token};

const CONNECT: Duration = Duration::from_secs(10);
/// From the first byte sent to the last byte read. A talk stream has its own limit.
const ANSWER: Duration = Duration::from_secs(30);

const TOKEN_HEADER: &str = "x-lina-token";
const CLIENT_HEADER: &str = "x-lina-client";

/// The calls of one paired device. Clones share their connections. Every call must run on a tokio runtime.
#[derive(Clone, Debug)]
pub struct Api {
    http: Client,
    server: ServerUrl,
    client: ClientName,
    token: Token,
}

/// What a pairing code was traded for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Paired {
    /// The secret of this device. The core shows it once.
    pub token: Token,
    /// The id of the pairing.
    pub id: String,
    /// The name the owner gave this device.
    pub name: String,
}

impl Api {
    /// The calls of the device that holds `token`.
    ///
    /// # Errors
    /// [`ApiError::Unreachable`] when the system's TLS setup cannot be used.
    pub fn new(server: ServerUrl, client: ClientName, token: Token) -> Result<Self, ApiError> {
        Ok(Self {
            http: http()?,
            server,
            client,
            token,
        })
    }

    /// Trades a pairing code, as the owner typed it, for this device's token.
    ///
    /// # Errors
    /// [`ApiError::Unauthorized`] when the code is wrong, used or too old, and the other cases of any call.
    pub async fn pair(server: &ServerUrl, client: ClientName, code: &str) -> Result<Paired, ApiError> {
        let request = http()?
            .post(server.path(&["pair"]))
            .header(CLIENT_HEADER, client.header());
        read(request.timeout(ANSWER).json(&json!({"code": code}))).await
    }

    /// The agents.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn agents(&self) -> Result<AgentList, ApiError> {
        read(self.get(&["agents"])).await
    }

    /// The goals, tasks and to-dos that are not finished.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn items(&self) -> Result<ItemList, ApiError> {
        read(self.get(&["goals", "items"])).await
    }

    /// The newest messages of a conversation, or the ones before `before`, at most `limit` of them (1 to 500).
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn talk_page(
        &self,
        of: &ConversationKey,
        before: Option<&MessageId>,
        limit: usize,
    ) -> Result<TalkPage, ApiError> {
        let request = self.get(&talk_path(of)).query(&[("limit", limit)]);
        read(request.query(&before.map(|id| [("before", id.as_str())]))).await
    }

    /// Sends a message. The core took it once the stream gives [`TalkEvent::Accepted`](crate::TalkEvent::Accepted).
    ///
    /// # Errors
    /// Any [`ApiError`], and [`ApiError::Unreachable`] when the core gives no whole answer in time.
    pub async fn send(&self, to: &ConversationKey, message: &OutgoingMessage) -> Result<TalkStream, ApiError> {
        let request = self.request(Method::POST, &talk_path(to)).json(message);
        // The body of a refusal counts too. Only the stream of a message that was let in has its own limit.
        let answer = async { accept(request.send().await.map_err(ApiError::unreachable)?).await };
        let answer = tokio::time::timeout(ANSWER, answer).await;
        answer
            .map_err(|silence| ApiError::Unreachable(Box::new(silence)))?
            .map(TalkStream::new)
    }

    /// Whether the history of a conversation holds a message, however old. The very first message of a conversation
    /// reads as not held, because nothing comes before it.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn holds(&self, conversation: &ConversationKey, message: &MessageId) -> Result<bool, ApiError> {
        // The core answers with an empty page when it does not know the message a page is asked for with.
        let request = self.get(&talk_path(conversation)).query(&[("limit", "1")]);
        let page: TalkPage = read(request.query(&[("before", message.as_str())])).await?;
        Ok(!page.messages.is_empty())
    }

    /// Adds a to-do of the owner.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn add_item(&self, item: &NewItem) -> Result<Item, ApiError> {
        read(self.post(&["goals", "items"]).json(item)).await
    }

    /// Answers a to-do. The core takes an approval only from a device the owner registered.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn answer(&self, item: &ItemId, answer: &Answer) -> Result<ItemList, ApiError> {
        read(self.post(&["goals", "items", item.as_str(), "answer"]).json(answer)).await
    }

    /// Ticks off to-dos that have evidence, all of them or none.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn check(&self, items: &[ItemId]) -> Result<ItemList, ApiError> {
        read(self.post(&["goals", "items", "check"]).json(&json!({"items": items}))).await
    }

    /// A ticket that opens the events socket once.
    pub(crate) async fn events_ticket(&self) -> Result<String, ApiError> {
        #[derive(Deserialize)]
        struct Issued {
            ticket: String,
        }
        let issued: Issued = read(self.post(&["events", "ticket"])).await?;
        Ok(issued.ticket)
    }

    /// The request for the events socket. It holds no token: with one, the core would leave the ticket unused.
    pub(crate) fn events_request(&self) -> RequestBuilder {
        self.http
            .get(self.server.path(&["events"]))
            .header(CLIENT_HEADER, self.client.header())
    }

    fn get(&self, path: &[&str]) -> RequestBuilder {
        self.request(Method::GET, path).timeout(ANSWER)
    }

    fn post(&self, path: &[&str]) -> RequestBuilder {
        self.request(Method::POST, path).timeout(ANSWER)
    }

    fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        let url: Url = self.server.path(path);
        self.http
            .request(method, url)
            .header(CLIENT_HEADER, self.client.header())
            .header(TOKEN_HEADER, self.token.header())
    }
}

fn talk_path(of: &ConversationKey) -> Vec<&str> {
    match of {
        ConversationKey::Agent(agent) => vec!["agents", agent.as_str(), "talk"],
        ConversationKey::Item(item) => vec!["goals", "items", item.as_str(), "talk"],
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "reqwest's feature `rustls` brings its own TLS provider here, so none has to be installed first"
)]
fn http() -> Result<Client, ApiError> {
    Client::builder()
        .connect_timeout(CONNECT)
        // The core never redirects, and a redirect would carry the token header to another host.
        .redirect(redirect::Policy::none())
        // The core is the owner's own machine, often on a private network a proxy cannot see.
        .no_proxy()
        .build()
        .map_err(ApiError::unreachable)
}

async fn read<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, ApiError> {
    let response = accept(request.send().await.map_err(ApiError::unreachable)?).await?;
    let body = response.bytes().await.map_err(ApiError::unreachable)?;
    serde_json::from_slice(&body).map_err(ApiError::contract)
}

async fn accept(response: Response) -> Result<Response, ApiError> {
    #[derive(Default, Deserialize)]
    struct Body {
        error: Reason,
    }
    #[derive(Default, Deserialize)]
    struct Reason {
        code: String,
        message: String,
    }
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    // A proxy in front of the core answers with a page of its own, which names no reason.
    let Body { error } = response.json().await.unwrap_or_default();
    // Only the core's own refusal is about the pairing. It ends the session and deletes the cache.
    if status == StatusCode::UNAUTHORIZED && !error.code.is_empty() {
        return Err(ApiError::Unauthorized);
    }
    Err(ApiError::Refused {
        status: status.as_u16(),
        code: error.code,
        message: error.message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No code of this workspace installs a TLS provider, so the one in reqwest's feature `rustls` has to do.
    #[test]
    fn a_client_is_built_without_an_installed_tls_provider() {
        http().expect("reqwest brings its own TLS provider");
    }

    #[test]
    fn a_printed_request_does_not_show_the_token() {
        let server = ServerUrl::parse("https://lina.example").unwrap();
        let api = Api::new(server, ClientName::Desktop, Token::new("s3cret").unwrap()).unwrap();
        let printed = format!("{:?}", api.get(&["agents"]));
        assert!(
            printed.contains(TOKEN_HEADER) && !printed.contains("s3cret"),
            "{printed}"
        );
    }
}
