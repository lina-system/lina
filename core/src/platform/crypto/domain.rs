//! The one registry of LINA's domain strings. docs/core/crypto.md lists the same strings, and a test compares them.

macro_rules! domains {
    ($($(#[$doc:meta])* $name:ident = $text:expr,)*) => {
        /// What a key, signature, ciphertext or hash was made for. One made for another purpose is not accepted.
        ///
        /// A string never changes once something was made with it: another algorithm or layout gets a new version.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Domain {
            $($(#[$doc])* $name,)*
        }

        impl Domain {
            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$name,)*];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$name => $text,)*
                }
            }
        }
    };
}

domains! {
    /// A release manifest (#1223).
    Release = "lina-release-v1",
    /// A statement that changes the release keys (#1223).
    KeySet = "lina-keyset-v1",
    /// The signed head of the vault's record chain (#2151).
    VaultCheckpoint = "lina.vault-checkpoint.v1",
    /// One record of the vault's chain. PostgreSQL computes the hash (#2137).
    VaultRecord = "lina.vault-record.v1",
    /// The rows that were there before the vault's chain began. PostgreSQL computes the hash (#2137).
    VaultRecordAnchor = "lina.vault-record-anchor.v1",
    /// The body of data encrypted at rest (#2147).
    EnvelopeBody = "lina.envelope-body.v1",
    /// The wrapped data key of data encrypted at rest (#2147).
    EnvelopeKey = "lina.envelope-key.v1",
    /// A key or sign-in value sealed to another device (#2150).
    KeyDelivery = "lina.key-delivery.v1",
    /// An address of the built-in large-file store.
    LargeFileAddress = lina_storage::large_files::ADDRESS_DOMAIN,
    /// The bearer an engine sends to the local MCP sign-in proxy.
    McpBearer = "lina.mcp-bearer.v1",
    /// A request body the MCP sign-in proxy keeps on disk for a retry.
    McpReplay = "lina.mcp-replay.v1",
    /// A reference to a saved web page that a person can quote.
    SourcePreview = "lina.source-preview.v1",
    /// The content hash of an agent's skill version. Stored.
    AgentSkill = "lina-agent-skill-v1",
    /// The content hash of a private kit version. Stored.
    PrivateKit = "lina-private-kit-v1",
}

impl Domain {
    pub const fn as_bytes(self) -> &'static [u8] {
        self.as_str().as_bytes()
    }

    /// #1223 fixed an empty context for its two strings, so they are told apart by the message prefix alone.
    pub(super) const fn ml_dsa_context(self) -> &'static [u8] {
        match self {
            Self::Release | Self::KeySet => b"",
            other => other.as_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const DOCS: &str = include_str!("../../../../docs/core/crypto.md");

    #[test]
    fn the_docs_list_every_domain_string_once_and_new_ones_have_one_form() {
        let ours: Vec<_> = Domain::ALL.iter().map(|domain| domain.as_str()).collect();
        let listed: Vec<_> = DOCS
            .lines()
            .filter_map(|line| line.strip_prefix("| `lina")?.split_once('`'))
            .map(|(rest, _)| format!("lina{rest}"))
            .collect();
        assert_eq!(listed, ours);
        assert_eq!(ours.iter().collect::<BTreeSet<_>>().len(), ours.len());

        let form = regex::Regex::new(r"^lina\.[a-z]+(-[a-z]+)*\.v[1-9][0-9]*$").unwrap();
        let older: Vec<_> = ours.iter().filter(|text| !form.is_match(text)).collect();
        assert_eq!(
            older,
            [
                &"lina-release-v1",
                &"lina-keyset-v1",
                &"lina-agent-skill-v1",
                &"lina-private-kit-v1"
            ]
        );
    }
}
