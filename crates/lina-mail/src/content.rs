// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An approved mail as the bytes that go out, and stored bytes as a record to compare.

use std::collections::BTreeSet;

use lettre::address::Envelope;
use lettre::message::header::{ContentTransferEncoding, ContentType};
use lettre::message::{Attachment, Body, Mailbox, Message, MultiPart, SinglePart};
use lina_api::backend::{
    AccountId, ApprovedSend, Fault, Finding, MailFile, ReceiverRecord, RecipientId,
};
use mail_parser::decoders::{base64::base64_decode, quoted_printable::quoted_printable_decode};
use mail_parser::{Encoding, MessageParser, MessagePart, MimeHeaders, PartType};

use crate::account::{MailAccount, address};
use crate::refused;

pub(crate) struct Mail {
    pub(crate) envelope: Envelope,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) fn write(account: &MailAccount, send: &ApprovedSend) -> Result<Mail, Fault> {
    if send.act.account != account.id {
        return Err(refused("the approval names another mail account"));
    }
    if !send.is_as_approved() {
        return Err(refused("the mail is not what was approved"));
    }
    let invalid = |what: &str| refused(format!("the mail cannot be written: {what}"));
    let recipients = send
        .act
        .recipients
        .iter()
        .map(|id| address(id.as_str()).ok_or_else(|| invalid("a recipient is not a mail address")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut message = Message::builder()
        .message_id(Some(send.message_id()))
        .from(Mailbox::new(None, account.sender.clone()));
    for recipient in &recipients {
        message = message.to(Mailbox::new(None, recipient.clone()));
    }
    if !send.subject.is_empty() {
        message = message.subject(&send.subject);
    }
    let text = SinglePart::plain(send.body.clone());
    let message = if send.attachments.is_empty() {
        message.singlepart(text)
    } else {
        let mut parts = MultiPart::mixed().singlepart(text);
        for file in &send.attachments {
            let kind = ContentType::parse(&file.mime).map_err(|_| invalid("a file type"))?;
            // Base64 keeps every byte. As text, a server may change the line ends.
            let bytes =
                Body::new_with_encoding(file.bytes.to_vec(), ContentTransferEncoding::Base64)
                    .map_err(|_| invalid("a file"))?;
            parts = parts.singlepart(Attachment::new(file.name.clone()).body(bytes, kind));
        }
        message.multipart(parts)
    }
    .map_err(|_| invalid("a header"))?;
    let bytes = message.formatted();
    // A mail that reads differently could never be confirmed, so it does not go out.
    if read(account, send, &bytes).map(|record| send.compare(&record)) != Some(Finding::Accepted) {
        return Err(invalid("it would not arrive exactly as approved"));
    }
    let envelope = Envelope::new(Some(account.sender.clone()), recipients)
        .map_err(|_| invalid("it has no recipient"))?;
    Ok(Mail { envelope, bytes })
}

/// `None` when the bytes are no mail or have another `Message-ID`. The search on the server also
/// finds ids that only contain the wanted one.
pub(crate) fn read(
    account: &MailAccount,
    send: &ApprovedSend,
    bytes: &[u8],
) -> Option<ReceiverRecord> {
    let mail = MessageParser::default().parse(bytes)?;
    let message_id = format!("<{}>", mail.message_id()?);
    if message_id != send.message_id() {
        return None;
    }
    let from = mail.from().and_then(|from| from.first()?.address());
    let account = match from {
        Some(from) if same_address(from, account.id.as_str()) => account.id.clone(),
        other => AccountId::new(other.unwrap_or("unknown sender")).ok()?,
    };
    let recipients: BTreeSet<_> = mail
        .all_to()
        .chain(mail.all_cc())
        .chain(mail.all_bcc())
        .flat_map(|list| list.iter())
        .map(|entry| {
            let address = entry.address().unwrap_or_default();
            let mut approved = send.act.recipients.iter();
            approved
                .find(|id| same_address(id.as_str(), address))
                .cloned()
                .or_else(|| RecipientId::new(address).ok())
                .unwrap_or_else(|| RecipientId::new("unreadable address").expect("a valid id"))
        })
        .collect();
    let mut body = String::new();
    let mut attachments = vec![];
    for (id, part) in mail.parts.iter().enumerate() {
        if mail.attachments.contains(&(id as u32)) {
            attachments.push(MailFile {
                name: part.attachment_name().unwrap_or_default().into(),
                mime: kind(part),
                bytes: decoded(part, bytes)?.into(),
            });
        } else if let PartType::Text(text) | PartType::Html(text) = &part.body {
            // Every part that is shown counts, also one that a server added.
            body.push_str(text);
        }
    }
    Some(ReceiverRecord {
        message_id,
        account,
        recipients,
        subject: mail.subject().unwrap_or_default().into(),
        body,
        attachments,
    })
}

/// Only the domain ignores case (RFC 5321, section 2.4).
fn same_address(one: &str, other: &str) -> bool {
    match (one.rsplit_once('@'), other.rsplit_once('@')) {
        (Some((name, domain)), Some((other_name, other_domain))) => {
            name == other_name && domain.eq_ignore_ascii_case(other_domain)
        }
        _ => false,
    }
}

fn kind(part: &MessagePart<'_>) -> String {
    // The default of a part without a type (RFC 2045, section 5.2).
    part.content_type().map_or("text/plain".into(), |kind| {
        format!(
            "{}/{}",
            kind.ctype(),
            kind.subtype().unwrap_or("octet-stream")
        )
    })
}

/// The bytes of a file. The parser itself turns the characters of a text file into UTF-8.
fn decoded(part: &MessagePart<'_>, mail: &[u8]) -> Option<Vec<u8>> {
    let raw = mail.get(part.raw_body_offset() as usize..part.raw_end_offset() as usize)?;
    match part.encoding {
        Encoding::None => Some(raw.to_vec()),
        Encoding::Base64 => base64_decode(raw),
        Encoding::QuotedPrintable => quoted_printable_decode(raw),
    }
}
