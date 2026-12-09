//! The events socket and its one-time ticket.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Uri;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Serialize;
use tokio::sync::Mutex;

use super::{App, Caller, query};
use crate::events;
use crate::work::PairingId;

struct Ticket {
    expires: Instant,
    pairing: Option<PairingId>,
}

/// 32 random bytes, hex-encoded, each kept with the instant it stops working and the pairing that asked for it.
pub(super) struct Tickets {
    life: Duration,
    open: Mutex<HashMap<String, Ticket>>,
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

    async fn issue(&self, pairing: Option<PairingId>) -> IssuedTicket {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system random source");
        let mut ticket = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            ticket.push_str(&format!("{byte:02x}"));
        }
        let mut open = self.open.lock().await;
        let now = Instant::now();
        // A ticket nobody redeems would stay until restart.
        open.retain(|_, entry| now < entry.expires);
        open.insert(
            ticket.clone(),
            Ticket {
                expires: now + self.life,
                pairing,
            },
        );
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
            Some(entry) if Instant::now() < entry.expires
        )
    }

    pub(super) async fn revoke(&self, pairing: PairingId) {
        self.open
            .lock()
            .await
            .retain(|_, entry| entry.pairing != Some(pairing));
    }
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/events/ticket", post(issue_ticket))
        .route("/events", get(changes))
}

async fn issue_ticket(
    State(app): State<Arc<App>>,
    Extension(caller): Extension<Caller>,
) -> Json<IssuedTicket> {
    Json(app.tickets.issue(caller.pairing()).await)
}

async fn changes(State(app): State<Arc<App>>, uri: Uri, upgrade: WebSocketUpgrade) -> Response {
    let since = query(&uri, "since");
    upgrade.on_upgrade(async move |socket| events::stream(socket, &app.services.store, since).await)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uuid::Uuid;

    use super::Tickets;
    use crate::work::PairingId;

    #[tokio::test]
    async fn revoking_a_pairing_drops_its_pending_tickets_and_keeps_others() {
        let tickets = Tickets::new(Duration::from_secs(60));
        let first = PairingId(Uuid::new_v4());
        let second = PairingId(Uuid::new_v4());

        let first_ticket = tickets.issue(Some(first)).await.ticket;
        let second_ticket = tickets.issue(Some(second)).await.ticket;
        let app_ticket = tickets.issue(None).await.ticket;

        tickets.revoke(first).await;

        assert!(!tickets.redeem(Some(&first_ticket)).await);
        assert!(tickets.redeem(Some(&second_ticket)).await);
        assert!(!tickets.redeem(Some(&second_ticket)).await);
        assert!(tickets.redeem(Some(&app_ticket)).await);
    }
}
