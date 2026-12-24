// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The events socket: `GET /api/lina/events`, opened with a ticket that works once (`core/src/platform/events.rs`).

use std::error::Error;
use std::time::Duration;

use futures_util::StreamExt;
use lina_native_state::{ChangeMessage, Cursor};
use reqwest::{StatusCode, Upgraded, header};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{Message, Role};

use crate::{Api, ApiError};

const OPEN: Duration = Duration::from_secs(15);

pub(crate) struct EventSocket {
    socket: WebSocketStream<Upgraded>,
    silence: Duration,
}

/// Why a socket gave no further message.
pub(crate) enum Closed {
    /// The core removed this device's pairing.
    Refused,
    /// The connection is gone, or useless.
    Lost,
}

impl EventSocket {
    /// Takes a new ticket and opens the socket where `since` left off.
    ///
    /// [`ApiError::Unauthorized`] always means the token. A ticket that was not taken is another refusal, and the next
    /// try takes a new one.
    pub(crate) async fn open(api: &Api, since: Option<&Cursor>, silence: Duration) -> Result<Self, ApiError> {
        let ticket = api.events_ticket().await?;
        let socket = timeout(OPEN, upgrade(api, &ticket, since))
            .await
            .map_err(|silence| ApiError::Unreachable(Box::new(silence)))??;
        Ok(Self { socket, silence })
    }

    pub(crate) async fn next(&mut self) -> Result<ChangeMessage, Closed> {
        loop {
            let message = match timeout(self.silence, self.socket.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(_)) | None) | Err(_) => return Err(Closed::Lost),
            };
            match message {
                Message::Text(text) => return serde_json::from_str(&text).map_err(|_| Closed::Lost),
                Message::Close(Some(frame)) if frame.code == CloseCode::Policy => return Err(Closed::Refused),
                Message::Close(_) => return Err(Closed::Lost),
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }
}

async fn upgrade(api: &Api, ticket: &str, since: Option<&Cursor>) -> Result<WebSocketStream<Upgraded>, ApiError> {
    let key = generate_key();
    let response = api
        .events_request()
        .query(&[("ticket", ticket)])
        .query(&since.map(|cursor| [("since", cursor.as_str())]))
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key)
        .send()
        .await
        .map_err(ApiError::unreachable)?;
    let status = response.status();
    if status != StatusCode::SWITCHING_PROTOCOLS {
        let (code, message) = ("socket_not_opened".to_owned(), String::new());
        return Err(ApiError::Refused {
            status: status.as_u16(),
            code,
            message,
        });
    }
    let accepted = response.headers().get(header::SEC_WEBSOCKET_ACCEPT);
    if accepted.is_none_or(|accept| accept.as_bytes() != derive_accept_key(key.as_bytes()).as_bytes()) {
        return Err(ApiError::contract(Box::<dyn Error + Send + Sync>::from(
            "not a websocket handshake",
        )));
    }
    let connection = response.upgrade().await.map_err(ApiError::unreachable)?;
    Ok(WebSocketStream::from_raw_socket(connection, Role::Client, None).await)
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;
    use crate::{ClientName, ServerUrl, Token};

    #[tokio::test]
    async fn a_socket_that_cannot_be_opened_does_not_tell_its_ticket() {
        // A port that was free a moment ago has no core on it.
        let port = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let server = ServerUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let api = Api::new(server, ClientName::Desktop, Token::new("t").unwrap()).unwrap();
        let error = upgrade(&api, "s3cret", None).await.err().unwrap();
        assert!(matches!(error, ApiError::Unreachable(_)));
        assert!(!format!("{error:?}").contains("s3cret"), "{error:?}");
    }
}
