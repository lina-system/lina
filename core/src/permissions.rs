//! Permissions domain: tool policy, owner questions, app-device pairings, redaction, and secrets.

pub(crate) mod ask;
pub mod decision;
pub mod desk;
pub mod floor;
pub mod keep;
pub mod mcp_oauth;
pub mod outward;
mod pairing;
pub mod passkey;
pub(crate) mod policy;
pub mod secrets;
pub mod send;
pub mod spend;
pub mod withdrawn;
pub mod words;
pub mod write_grant;

pub use ask::grant::ApprovalRef;
#[cfg(feature = "test-tools")]
pub use ask::grant::{grant as test_call_grant, take as test_call_grant_take};
pub use ask::todo::content_version;
pub use pairing::{
    Pairing, PairingId, pairing_active, pairing_by_token, pairing_redeem, pairing_remove,
    pairing_start, pairing_still_active, pairings,
};
/// The masking every core and node shares.
pub use psyche_masking as redact;
pub use secrets::{SecretAction, SecretBy, SecretUse, connection_read, secret_use};
