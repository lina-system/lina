//! The events socket and its one-time ticket.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Uri;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::Mutex;

use super::{App, query};
use crate::events;

/// 32 random bytes, hex-encoded, each kept with the instant it stops working.
pub(super) struct Tickets {
    life: Duration,
    open: Mutex<HashMap<String, Instant>>,
}

#[derive(Serialize)]
struct IssuedTicket {
    ticket: String,
    expires_in: u64,
}

impl Tickets {
    pub(super) fn new(life: Duration) -> Self {
        Self {
            life,
            open: Mutex::default(),
        }
    }

    async fn issue(&self) -> IssuedTicket {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system random source");
        let mut ticket = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            ticket.push_str(&format!("{byte:02x}"));
        }
        let mut open = self.open.lock().await;
        let now = Instant::now();
        // A ticket nobody redeems would stay until restart.
        open.retain(|_, end| now < *end);
        open.insert(ticket.clone(), now + self.life);
        IssuedTicket {
            ticket,
            expires_in: self.life.as_secs(),
        }
    }

    pub(super) async fn redeem(&self, ticket: Option<&str>) -> bool {
        let Some(ticket) = ticket else {
            return false;
        };
        matches!(
            self.open.lock().await.remove(ticket),
            Some(end) if Instant::now() < end
        )
    }
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/events/ticket", post(issue_ticket))
        .route("/events", get(changes))
}

async fn issue_ticket(State(app): State<Arc<App>>) -> Json<IssuedTicket> {
    Json(app.tickets.issue().await)
}

async fn changes(State(app): State<Arc<App>>, uri: Uri, upgrade: WebSocketUpgrade) -> Response {
    let since = query(&uri, "since");
    upgrade.on_upgrade(async move |socket| events::stream(socket, &app.services.store, since).await)
}
