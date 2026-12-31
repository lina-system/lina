// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::collections::BTreeMap;

use crate::LinaDomain;

/// All LINA migrations in the shape of Psyche's `Contract::schemas`.
///
/// Pass the whole map to `products::migrate` with the host's stable product ID.
/// Install the same histories on restore and bind local roles again. Psyche
/// discovers the tables for backup and supplies immutable `seat` and `source`
/// columns, row policies and withdrawal triggers on every table.
///
/// Scope each transaction to the bound seat. Write a registered source for
/// an original or the core's `record:<seq>` with all parents in `made_from`
/// for a derivative. Domain IDs are opaque references within that scope.
/// They neither grant access nor replace the source link. Resolve references
/// through the owning domain, which checks holder access within the seat.
pub fn product_schemas() -> BTreeMap<String, Vec<String>> {
    LinaDomain::ALL
        .into_iter()
        .map(|domain| {
            let history = domain
                .migrations()
                .iter()
                .map(|sql| sql.to_string())
                .collect();
            (domain.product_namespace(), history)
        })
        .collect()
}

impl LinaDomain {
    /// Physical PostgreSQL namespace for this logical [schema name](Self::schema_name).
    pub fn product_namespace(self) -> String {
        format!("product_{}", self.schema_name())
    }

    // One statement per version starting at 1. Append only, since Psyche
    // checksums the exact bytes of each previous statement independently.
    fn migrations(self) -> &'static [&'static str] {
        match self {
            Self::Identity => &[
                "CREATE TABLE account_links (service text, account_ref text, holder_kind text, \
                 holder_id text, decision text)",
            ],
            // A request and its answer have independent provenance. For a
            // messenger handoff the source identifies the original, with no body copy.
            Self::Talk => &[
                "CREATE TABLE messages (conversation_id text, turn_index bigint, role text, \
                 agent_id text, state text, masked_body text, deadline timestamptz)",
                // The core's journal in the order it was written. `write_id` names one attempt to
                // write a row, so a writer knows its own row from one that another put there. A row names no person and quotes
                // nobody, so its source is the ledger's and outlives a withdrawal. `request_id` is
                // the message, goal or card, and `origin_id` the message its content comes from.
                "CREATE TABLE journal (global_seq bigint, write_id uuid, request_id uuid, \
                 log_seq bigint, origin_id uuid, kind text, content boolean, shape text)",
                // The whole entry, under the source of the message in `origin_id`.
                "CREATE TABLE contents (request_id uuid, log_seq bigint, body text)",
                // Which session of the agent runtime continues a conversation.
                "CREATE TABLE runtime_sessions (conversation_id text, agent_id text, \
                 session_id text, bound_at timestamptz)",
            ],
            Self::Goals => &[
                "CREATE TABLE goals (goal_id text, owner_id text, agent_id text, \
                 expected_ref text, status text, plan_version bigint)",
                "CREATE TABLE evidence (goal_id text, plan_version bigint, evidence_ref text, \
                 state text)",
            ],
            Self::Channels => &[
                "CREATE TABLE originals (holder_kind text, holder_id text, instance text, \
                 native_event_id text, revision text, observed_at timestamptz, \
                 received_at timestamptz, masked_body text)",
                // What a messenger message has besides its original, under the same source.
                "CREATE TABLE details (room_id text, room_name text, author_id text, \
                 author_name text, sent_us bigint, edited_us bigint, attachments jsonb)",
                // How the last pass over an account went. No code means that it was complete.
                "CREATE TABLE passes (instance text, cursor text, code text, stored_at timestamptz)",
                // Without a room it is the whole account.
                "CREATE TABLE exclusions (instance text, room_id text)",
            ],
            // Routine expiry clears raw_ref and records when. The source and
            // derivatives stay live until an explicit withdrawal.
            Self::Capture => &[
                "CREATE TABLE originals (holder_id text, instance text, native_event_id text, \
                 revision text, source_kind text, observed_at timestamptz, received_at timestamptz, \
                 raw_ref text, raw_expired_at timestamptz)",
            ],
            // An approval binds the agent. The act key survives handoff.
            Self::Permissions => &[
                "CREATE TABLE approvals (approval_id text, agent_id text, act_key text, state text)",
                "CREATE TABLE attempts (act_key text, attempt bigint, agent_id text, \
                 account_id text, authority_kind text, authority_id text, state text)",
                // What happened to each send, one row per event, under the ledger's source. The
                // hashes tell whether two sends are the same without saying what they are.
                "CREATE TABLE dispatches (card_id uuid, log_seq bigint, event text, at_ms bigint, \
                 attempt bigint, act_hash bytea, receiver_hash bytea)",
                // What a reply asked to send, under the source of its request.
                "CREATE TABLE mails (request_id uuid, log_seq bigint, position bigint, content text)",
                "CREATE TABLE mail_files (request_id uuid, log_seq bigint, mail bigint, \
                 position bigint, content bytea)",
                // The records of Psyche's shared backend. Its `Store` says what each column means.
                "CREATE TABLE backend_records (key text, version bigint, body text)",
            ],
            // Only the holder's handles and grants belong here. Sign-in
            // values never leave the credential provider for storage.
            Self::Vault => &[
                "CREATE TABLE credential_handles (holder_id text, credential_id text, \
                 site text, state text)",
                "CREATE TABLE sign_in_grants (holder_id text, grant_id text, credential_id text, \
                 agent_id text, task_id text, site text, state text)",
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_domain_registers_its_own_tables_under_a_product_namespace() {
        use LinaDomain::*;

        let mut schemas = product_schemas();
        for (domain, first_table) in [
            (Identity, "account_links"),
            (Talk, "messages"),
            (Goals, "goals"),
            (Channels, "originals"),
            (Capture, "originals"),
            (Permissions, "approvals"),
            (Vault, "credential_handles"),
        ] {
            let name = format!("product_{}", domain.schema_name());
            let history = schemas.remove(&name).unwrap();
            assert!(history[0].starts_with(&format!("CREATE TABLE {first_table} (")));
        }
        assert!(schemas.is_empty());
    }
}
