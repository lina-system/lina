// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An approved send with its content, and what the receiver has of it.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use super::act::{Attachment, ContentDigest, OutwardAct};
use super::id::{AccountId, RecipientId};
use crate::digest::sha256;
use crate::uuid::Uuid;

/// A copy of a file. What happens to the original later changes nothing about it.
#[derive(Clone, PartialEq, Eq)]
pub struct MailFile {
    pub name: String,
    /// The media type, such as `application/pdf`.
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

impl MailFile {
    /// The SHA-256 of the bytes.
    pub fn digest(&self) -> ContentDigest {
        ContentDigest(sha256(&self.bytes))
    }

    /// The file as an [`OutwardAct`] names it.
    pub fn approved(&self) -> Attachment {
        Attachment {
            name: self.name.clone(),
            mime: self.mime.clone(),
            digest: self.digest(),
        }
    }
}

impl fmt::Debug for MailFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, mime, bytes } = self;
        write!(f, "MailFile({name:?}, {mime:?}, {} bytes)", bytes.len())
    }
}

/// Exactly what the owner approved. The subject is in the act, and the body and the files match
/// the digests there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedSend {
    /// Stable for this attempt. Give it to a receiver that supports idempotency keys.
    pub id: Uuid,
    pub act: OutwardAct,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<MailFile>,
    /// When this attempt began. A receiver's record that ends before then proves nothing.
    pub started_at: u64,
}

/// What a receiver has on record, such as a mail in the folder of sent mail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverRecord {
    pub message_id: String,
    /// The account the record was read under.
    pub account: AccountId,
    pub recipients: BTreeSet<RecipientId>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<MailFile>,
}

impl ApprovedSend {
    /// The `Message-ID` this attempt goes out with, which [`ApprovedSend::compare`] looks for.
    pub fn message_id(&self) -> String {
        format!("<{}@lina.local>", self.id)
    }

    /// Whether the content still is what the owner approved. An adapter asks right before it sends.
    pub fn is_as_approved(&self) -> bool {
        let files: Vec<_> = self.attachments.iter().map(MailFile::approved).collect();
        self.subject == self.act.subject
            && ContentDigest(sha256(self.body.as_bytes())) == self.act.body
            && files == self.act.attachments
    }

    /// What `record` says about this attempt. Only the message id identifies it, and only the
    /// approved content completes it. [`RuntimeBackend::find`](crate::backend::RuntimeBackend::find) uses this for what it reads.
    pub fn compare(&self, record: &ReceiverRecord) -> Finding {
        let bare = |id: &str| id.trim().trim_matches(['<', '>']).to_owned();
        if bare(&record.message_id) != bare(&self.message_id())
            || record.account != self.act.account
        {
            return Finding::Inconclusive;
        }
        // Mail servers fold long headers, change line ends and add a last one.
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines = |text: &str| text.replace("\r\n", "\n").trim_end_matches('\n').to_owned();
        fn files(files: &[MailFile]) -> Vec<(&str, String, &[u8])> {
            let kind = |file: &MailFile| {
                // Without parameters, which a provider adds or leaves out.
                let mime = file.mime.split(';').next().unwrap_or_default();
                mime.trim().to_ascii_lowercase()
            };
            let mut files: Vec<_> = (files.iter())
                .map(|file| (file.name.as_str(), kind(file), &file.bytes[..]))
                .collect();
            files.sort();
            files
        }
        let same = record.recipients == self.act.recipients
            && words(&record.subject) == words(&self.subject)
            && lines(&record.body) == lines(&self.body)
            && files(&record.attachments) == files(&self.attachments);
        if same {
            Finding::Accepted
        } else {
            Finding::Altered
        }
    }
}

/// What a look at the receiver's own record says about an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The receiver has it, exactly as it was approved.
    Accepted,
    /// The receiver has this attempt with another recipient, subject, body or file.
    Altered,
    /// A complete check shows that the receiver does not have it. An empty or late list does not.
    NotAccepted,
    Inconclusive,
}
