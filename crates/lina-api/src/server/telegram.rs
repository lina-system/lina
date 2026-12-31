// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The routes of the Telegram bridge. Psyche's messenger replaces them (decision 0038), so
//! nothing else in the server uses this file.

use std::io::BufReader;
use std::net::TcpStream;

use super::{Answer, not_found};
use crate::engine::{Engine, Refusal};
use crate::http::Request;

/// A message carries its text twice and what it replies to.
const MESSAGE_BODY: usize = 1024 * 1024;

pub(super) fn route(
    engine: &Engine,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
) -> Result<Answer, Refusal> {
    let take = match path {
        ["inbound"] => Engine::telegram_inbound,
        ["outbox", "claim"] => Engine::telegram_claim,
        ["outbox", "receipt"] => Engine::telegram_receipt,
        _ => return Err(not_found()),
    };
    request.expect("POST")?;
    if request.header("x-lina-client") != Some("telegram") {
        return Err(Refusal::new(
            400,
            "invalid_client",
            "only the Telegram bridge uses this route",
        ));
    }
    let body = request.body(reader, MESSAGE_BODY)?;
    take(engine, &body).map(Answer::Json)
}
