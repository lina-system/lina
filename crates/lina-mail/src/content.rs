// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An approved mail as the bytes that go out, and stored bytes as a record to compare.

use std::collections::BTreeSet;

use lettre::address::Envelope;
use lettre::message::header::{ContentTransferEncoding, ContentType};
use lettre::message::{Attachment, Body, Mailbox, Message, MultiPart, SinglePart};
use lina_contract::fault::Fault;
use lina_contract::outward::id::{AccountId, RecipientId};
use lina_contract::outward::{ApprovedSend, Finding, MailFile, ReceiverRecord};
use mail_parser::{MessageParser, MessagePart, PartRole};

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
    let headers = mail.root().headers();
    if headers.all("Message-ID").count() != 1 {
        return None;
    }
    let message_id = format!("<{}>", mail.message_id()?);
    if message_id != send.message_id() {
        return None;
    }
    let senders: Vec<_> = mail
        .all_from()
        .flat_map(|list| list.mailboxes())
        .map(|sender| sender.address().unwrap_or_default())
        .collect();
    let account = match senders[..] {
        [sender] if same_address(sender, account.id.as_str()) => account.id.clone(),
        _ => AccountId::new(format!("senders {senders:?}")).ok()?,
    };
    let recipients: BTreeSet<_> = mail
        .all_to()
        .chain(mail.all_cc())
        .chain(mail.all_bcc())
        .flat_map(|list| list.mailboxes())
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
    for part in mail.root().parts() {
        match part.role() {
            PartRole::Container => {}
            // Every part counts, also one that a server added. The approved body is plain text,
            // so what is shown in another way, such as HTML, is something else.
            PartRole::TextBody | PartRole::CopiedBody if kind(&part) == "text/plain" => {
                body.push_str(&part.text()?);
            }
            _ => {
                attachments.push(MailFile {
                    name: part.attachment_name().unwrap_or_default().into(),
                    mime: kind(&part),
                    bytes: part.decoded().into(),
                });
            }
        }
    }
    Some(ReceiverRecord {
        message_id,
        account,
        recipients,
        // A second one makes it another subject, whichever of them a reader shows.
        subject: headers
            .all("Subject")
            .map(|subject| subject.value().as_text().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
            .join(" / "),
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
