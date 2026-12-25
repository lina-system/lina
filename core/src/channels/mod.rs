//! Outside messenger accounts, rooms, messages, and delivery.

pub mod backfill;
pub mod intake;
pub(crate) mod notice;
pub mod passes;
pub mod readers;
pub(crate) mod records;
pub(crate) mod routes;

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error("line {line} of the export breaks a rule: {rule}")]
    Export { line: usize, rule: &'static str },
    #[error("no stored room {room} is read through the account {account} of channel {channel}")]
    NoRoom {
        channel: String,
        account: String,
        room: String,
    },
    #[error(
        "channel {channel} has no connected account {account}, or the name is already another account's"
    )]
    Name { channel: String, account: String },
    #[error("{0}")]
    Pass(String),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
