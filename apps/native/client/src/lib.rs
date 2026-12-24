// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Client library of the native LINA apps.
//!
//! [`Session`] is the entry point. It keeps a [`ClientState`] in step with the core on a tokio runtime the app gives
//! it, and its own calls may be made from any thread and awaited on any executor, such as a UI toolkit's:
//!
//! ```no_run
//! # use lina_native_client::{Api, Cache, ClientName, ConversationKey, OutgoingMessage, ServerUrl, Session, Timing};
//! # async fn app(runtime: &tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error>> {
//! let server = ServerUrl::parse("https://lina.example")?;
//! let paired = Api::pair(&server, ClientName::Desktop, "ABCD-EFGH").await?;
//! let api = Api::new(server.clone(), ClientName::Desktop, paired.token)?;
//! let session = Session::start(runtime, api, Some(Cache::new("cache.json", &server)), Timing::default());
//!
//! loop {
//!     session.changed().await;
//!     for change in session.drain_changes(64) {
//!         session.read(|state| println!("{change:?}: {} agents", state.agents().len()));
//!     }
//! }
//! # }
//! ```
//!
//! The state itself is the crate `lina-native-state`, which has no I/O. Its types are exported here too.
#![warn(missing_docs)]

mod api;
mod backoff;
mod cache;
mod error;
mod events;
mod server;
mod session;
mod talk_stream;
mod write;

pub use api::{Api, Paired};
pub use backoff::Timing;
pub use cache::{Cache, Generation, Stored};
pub use error::ApiError;
pub use lina_native_state::*;
pub use server::{ClientName, InvalidServerUrl, InvalidToken, ServerUrl, Token};
pub use session::Session;
pub use talk_stream::{Accepted, Delivery, TalkEvent, TalkStream};
pub use write::{Answer, NewItem, OutgoingMessage};
