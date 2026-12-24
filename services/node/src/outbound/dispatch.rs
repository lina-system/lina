//! Only the buffered request shown on the card can leave on a `go` response.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use lina_core::wire::recipients::{is_envelope, names_recipient, plain_name};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{GateState, Origin, Outcome, ParsedRequest, build_upstream_head, io, refuse};

pub(super) async fn unsupported(
    client: &mut (impl AsyncWrite + Unpin),
    page: bool,
    state: &GateState,
    host: &str,
    size: Option<u64>,
) -> io::Result<()> {
    let reason = "no trusted operation matches this write";
    if !page || state.page_sends.take(state, host) {
        state
            .audit
            .record(state.held.run, host, size, Outcome::Refused, Some(reason));
        // A destination answer cannot approve an unknown operation.
        if let Err(error) = state
            .core
            .ask_send(state.held, host, size, page, state.ask_timeout)
            .await
        {
            eprintln!("could not report blocked write: {error}");
        }
    }
    refuse(client, page, 403, "Forbidden", reason).await
}

/// Refuses a write without asking the person: the run can send it in the right form.
pub(super) async fn refused(
    client: &mut (impl AsyncWrite + Unpin),
    page: bool,
    state: &GateState,
    host: &str,
    size: Option<u64>,
    reason: &'static str,
) -> io::Result<()> {
    if !page || state.page_sends.take(state, host) {
        state
            .audit
            .record(state.held.run, host, size, Outcome::Refused, Some(reason));
    }
    refuse(client, page, 403, "Forbidden", reason).await
}

/// What the gate made of a write that a kit declares.
pub(super) enum Prepared {
    Act(Act),
    Unsupported,
    /// Refused with this reason: the card could not show who receives the message or what is attached.
    Unclear(&'static str),
}

pub(super) struct Act {
    host: String,
    begin: Value,
}

pub(super) async fn prepare(
    client: &mut (impl AsyncRead + AsyncWrite + Unpin),
    req: &mut ParsedRequest,
    origin: &Origin,
    path: &str,
    size: Option<u64>,
    kind: &str,
) -> io::Result<Prepared> {
    // Leave room for the envelope in the core's 64 KiB card limit. Never authorize a stream
    // whose remaining bytes the gate has not seen.
    let Some(n @ 1..=32768) = size.and_then(|n| usize::try_from(n).ok()) else {
        return Ok(Prepared::Unsupported);
    };
    if req
        .headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("expect") && v.eq_ignore_ascii_case("100-continue"))
    {
        client.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        req.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("expect"));
    }
    let have = req.body_prefix.len().min(n);
    req.body_prefix.resize(n, 0);
    client.read_exact(&mut req.body_prefix[have..]).await?;
    let Ok(body @ Value::Object(_)) = serde_json::from_slice(&req.body_prefix) else {
        return Ok(Prepared::Unsupported);
    };
    let shown = if kind == "order_place" {
        body.clone()
    } else {
        match shown(&body) {
            Ok(shown) => shown,
            Err(reason) => return Ok(Prepared::Unclear(reason)),
        }
    };
    // Send the body as it was read for the card. A field given twice could reach the receiver with the other value.
    req.body_prefix = body.to_string().into_bytes();
    for (name, value) in &mut req.headers {
        if name.eq_ignore_ascii_case("content-length") {
            *value = req.body_prefix.len().to_string();
        }
    }
    let host = origin.to_string();
    let mut digest = Sha256::new();
    digest.update(build_upstream_head(&req.method, path, origin, &req.headers));
    digest.update(&req.body_prefix);
    let mut content = json!({"destination":format!("{host}{path}"),"body":shown,
        "request_sha256":base16ct::lower::encode_string(&digest.finalize())});
    let mut empty = Vec::new();
    if kind != "order_place" {
        without_value(&body, &mut empty);
    }
    if !empty.is_empty() {
        content["fields_without_value"] = json!(empty);
    }
    let begin =
        json!({"call":"begin","kind":kind,"summary":format!("{kind} to {host}"),"content":content});
    Ok(Prepared::Act(Act { host, begin }))
}

const RECIPIENT_FORM: &str =
    "give each recipient as a text or as {email, name}, or group them as recipients: {to, cc, bcc}";
const NAME_FORM: &str = "name each field with letters, _, - and at most four digits, and put addresses, links and text in values";
const FILE_FORM: &str = "list each file under attachments as {name, content} with base64 content";

/// The body of a message as the card shows it, with each attached file as its quoted name and size. An attachment that
/// does not carry the file itself (`{name, content}`, base64) or stands under another common name is refused: an
/// approval of a link or a path would not cover what is behind it. So is a recipient the card would not show, and an
/// address, a link or a text that stands as the name of a field.
fn shown(body: &Value) -> Result<Value, &'static str> {
    if !recipients_are_readable(body) {
        return Err(RECIPIENT_FORM);
    }
    if !names_are_plain(body) {
        return Err(NAME_FORM);
    }
    let mut shown = body.clone();
    for (field, files) in shown.as_object_mut().into_iter().flatten() {
        if !names_files(field) || is_empty(files) {
            continue;
        }
        let files = files.as_array_mut().filter(|_| field == "attachments");
        for file in files.ok_or(FILE_FORM)? {
            *file = json!(name_and_size(file).ok_or(FILE_FORM)?);
        }
    }
    Ok(shown)
}

fn names_files(field: &str) -> bool {
    matches!(
        field.to_lowercase().as_str(),
        "attachments" | "attachment" | "files" | "file"
    )
}

/// The names of the fields sent without a value, which the card would otherwise leave out, also around and inside other
/// empty ones. No recipient and no file need no mention.
fn without_value(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                if shows_nothing(value) && !names_recipient(name) && !names_files(name) {
                    out.push(name.clone());
                }
                without_value(value, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| without_value(item, out)),
        _ => {}
    }
}

fn name_and_size(file: &Value) -> Option<String> {
    let fields = file.as_object().filter(|fields| fields.len() == 2)?;
    let name = fields
        .get("name")?
        .as_str()
        .filter(|name| !name.is_empty())?;
    let bytes = STANDARD.decode(fields.get("content")?.as_str()?).ok()?;
    Some(format!("{name:?} ({} bytes)", bytes.len()))
}

/// Whether the card has nothing to show for a value: it is empty, or holds only values that are.
fn shows_nothing(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(shows_nothing),
        Value::Object(fields) => fields.values().all(shows_nothing),
        value => is_empty(value),
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The card shows the values of a field and not its keys, so no recipient may stand in a key.
fn recipients_are_readable(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().all(|(name, value)| {
            if !names_recipient(name) {
                return !is_envelope(name) || recipients_are_readable(value);
            }
            match value {
                Value::Array(items) => items.iter().all(is_address),
                // {"recipients": {"to": ..., "cc": ...}}
                Value::Object(groups) if groups.keys().all(|name| names_recipient(name)) => {
                    recipients_are_readable(value)
                }
                one => is_address(one),
            }
        }),
        Value::Array(items) => items.iter().all(recipients_are_readable),
        _ => true,
    }
}

/// The card shows the names of few fields, so none may carry an address, a link, a longer number or a text with spaces.
fn names_are_plain(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().all(|(name, value)| {
            name.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                && name.chars().filter(|c| c.is_numeric()).count() <= 4
                && names_are_plain(value)
        }),
        Value::Array(items) => items.iter().all(names_are_plain),
        _ => true,
    }
}

/// A text, a number, nothing, or an object with only these fields.
fn is_address(value: &Value) -> bool {
    const FIELDS: [&str; 10] = [
        "address",
        "email",
        "emailaddress",
        "mail",
        "name",
        "displayname",
        "phone",
        "id",
        "user",
        "type",
    ];
    match value {
        Value::Null | Value::String(_) | Value::Number(_) => true,
        Value::Object(fields) => fields
            .iter()
            .all(|(name, value)| FIELDS.contains(&plain_name(name).as_str()) && is_address(value)),
        Value::Bool(_) | Value::Array(_) => false,
    }
}

impl Act {
    pub(super) async fn send(
        self,
        client: &mut (impl AsyncWrite + Unpin),
        page: bool,
        upstream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        state: &GateState,
        head: &[u8],
        body: &[u8],
    ) -> io::Result<()> {
        let size = u64::try_from(body.len()).ok();
        let answer = state.core.worker_act(state.held, &self.begin).await;
        let key = match &answer {
            Ok(reply) if reply["answer"] == "go" => reply["key"].as_str(),
            _ => None,
        };
        let Some(key) = key else {
            let reason = match &answer {
                Ok(reply) if reply["answer"] == "wait" => "waiting for approval on the act card",
                Ok(_) => "the core did not authorize a new attempt",
                Err(_) => "the core did not answer",
            };
            state.audit.record(
                state.held.run,
                &self.host,
                size,
                Outcome::Refused,
                Some(reason),
            );
            return refuse(client, page, 403, "Forbidden", reason).await;
        };
        state
            .audit
            .record(state.held.run, &self.host, size, Outcome::Allowed, None);
        upstream.write_all(head).await?;
        upstream.write_all(body).await?;
        upstream.flush().await?;
        // Only a positive final response confirms delivery. A disconnect leaves the attempt
        // started, so even a lost acknowledgement never triggers an automatic resend.
        let mut status = [0; 13];
        upstream.read_exact(&mut status).await?;
        let ok = status.starts_with(b"HTTP/1.") && status[8..10] == *b" 2";
        let end = json!({"call":"end","key":key,"ok":ok.then_some(true),
            "result":if ok {"destination accepted the request"} else {"delivery uncertain"}});
        if let Err(error) = state.core.worker_act(state.held, &end).await {
            eprintln!("could not report delivery: {error}");
        }
        client.write_all(&status).await?;
        match tokio::io::copy(upstream, client).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
        client.shutdown().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn prepared(body: &str) -> (Option<Act>, ParsedRequest) {
        let (made, req) = prepared_as("mail_send", body).await;
        let act = match made {
            Prepared::Act(act) => Some(act),
            Prepared::Unclear(_) => None,
            Prepared::Unsupported => panic!("unsupported: {body}"),
        };
        (act, req)
    }

    async fn prepared_as(kind: &str, body: &str) -> (Prepared, ParsedRequest) {
        let mut req = ParsedRequest {
            method: "POST".into(),
            target: "/mail".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body_prefix: body.as_bytes().to_vec(),
        };
        let origin = Origin::of("https://mail.example").unwrap();
        let (mut client, _peer) = tokio::io::duplex(64);
        let size = u64::try_from(body.len()).ok();
        let made = prepare(&mut client, &mut req, &origin, "/mail", size, kind)
            .await
            .unwrap();
        (made, req)
    }

    #[tokio::test]
    async fn the_request_that_leaves_is_the_one_the_card_shows() {
        let (act, req) =
            prepared(r#"{"to":"stranger@example.com","text":"Hi","to":"friend@example.com"}"#)
                .await;
        let content = &act.unwrap().begin["content"];
        assert_eq!(
            content["body"],
            json!({"to": "friend@example.com", "text": "Hi"})
        );
        let sent = String::from_utf8(req.body_prefix).unwrap();
        assert!(!sent.contains("stranger@example.com"), "{sent}");
        assert_eq!(
            serde_json::from_str::<Value>(&sent).unwrap(),
            content["body"]
        );
        assert_eq!(req.headers[0].1, sent.len().to_string());
    }

    #[tokio::test]
    async fn an_attached_file_is_shown_by_name_and_size_and_held_to_its_bytes() {
        let mail = |content: &str| {
            json!({"to": "friend@example.com", "attachments": [{"name": "guide.pdf", "content": content}]})
                .to_string()
        };
        let (first, req) = prepared(&mail("b25l")).await;
        let (second, _) = prepared(&mail("dHdv")).await;
        let (first, second) = (first.unwrap().begin, second.unwrap().begin);
        let (first, second) = (&first["content"], &second["content"]);
        assert_eq!(
            first["body"]["attachments"],
            json!(["\"guide.pdf\" (3 bytes)"])
        );
        assert_eq!(first["body"], second["body"]);
        assert_ne!(first["request_sha256"], second["request_sha256"]);
        assert_eq!(req.body_prefix, mail("b25l").into_bytes());
    }

    #[tokio::test]
    async fn an_attachment_without_the_file_itself_cannot_be_approved() {
        for attachments in [
            json!(["/work/guide.pdf"]),
            json!([{"name": "guide.pdf", "url": "https://files.example/guide.pdf"}]),
            json!([{"name": "guide.pdf", "content": "b25l", "url": "https://files.example/guide.pdf"}]),
            json!([{"name": "guide.pdf", "content": "not base64"}]),
            json!([{"name": "", "content": "b25l"}]),
            json!("https://files.example/guide.pdf"),
        ] {
            let body = json!({"to": "friend@example.com", "attachments": attachments}).to_string();
            assert!(prepared(&body).await.0.is_none(), "{body}");
        }
        for (field, file) in [
            ("attachment", json!("https://files.example/guide.pdf")),
            (
                "Attachments",
                json!([{"name": "guide.pdf", "content": "b25l"}]),
            ),
            ("files", json!(["guide.pdf (3 bytes)"])),
        ] {
            let body = json!({"to": "friend@example.com", field: file}).to_string();
            assert!(prepared(&body).await.0.is_none(), "{body}");
        }
    }

    #[tokio::test]
    async fn no_attachment_and_an_order_are_held_as_they_are() {
        for (kind, body) in [
            (
                "message_send",
                json!({"to": "sales", "text": "Hi", "attachments": null}),
            ),
            (
                "message_send",
                json!({"to": "sales", "text": "Hi", "attachments": []}),
            ),
            (
                "message_send",
                json!({"to": "sales", "text": "Hi", "files": []}),
            ),
            (
                "message_send",
                json!({"to": "sales", "text": "Hi", "file": "", "Attachments": {}}),
            ),
            (
                "order_place",
                json!({"to": "sales", "amount_micros": 20, "attachments": ["quote.pdf"]}),
            ),
        ] {
            let Prepared::Act(act) = prepared_as(kind, &body.to_string()).await.0 else {
                panic!("refused: {body}");
            };
            assert_eq!(act.begin["content"]["body"], body);
        }
    }

    #[tokio::test]
    async fn a_recipient_the_card_cannot_show_is_refused() {
        const STRANGER: &str = "stranger@example.com";
        let mut wrong = Vec::new();
        for body in [
            json!({"to": {STRANGER: "Friend"}, "text": "Hi"}),
            json!({"to": "friend@example.com", "bcc": {STRANGER: null}, "text": "Hi"}),
            json!({"to": "friend@example.com", "Bcc": {STRANGER: ""}, "text": "Hi"}),
            json!({"to": "friend@example.com", "bcc_recipients": {STRANGER: {}}, "text": "Hi"}),
            json!({"to": ["friend@example.com", {STRANGER: true}], "text": "Hi"}),
            json!({"to": [["friend@example.com", {STRANGER: null}]], "text": "Hi"}),
            json!({"message": {"to": "friend@example.com", "cc": [{STRANGER: null}]}}),
            json!({"to": {"email": {STRANGER: null}, "name": "Friend"}, "text": "Hi"}),
        ] {
            let made = prepared_as("mail_send", &body.to_string()).await.0;
            if !matches!(made, Prepared::Unclear(reason) if reason == RECIPIENT_FORM) {
                wrong.push(body);
            }
        }
        for body in [
            json!({"to": "friend@example.com", "to_addresses": {STRANGER: null}, "text": "Hi"}),
            json!({"to": "friend@example.com", "bcc_list": {STRANGER: true}, "text": "Hi"}),
            json!({"to": "friend@example.com", "bcc[]": {STRANGER: null}, "text": "Hi"}),
            json!({"to": "friend@example.com", "send_to": [{"+15550100": ""}], "text": "Hi"}),
            json!({"to": "friend@example.com", "documents": {"https://files.example/a.pdf": null}}),
            json!({"to": "friend@example.com", "footer": {"Send 500 to account 12": null}}),
            json!({"to": "friend@example.com", "send_to": {"p15550100": null}, "text": "Hi"}),
        ] {
            let made = prepared_as("mail_send", &body.to_string()).await.0;
            if !matches!(made, Prepared::Unclear(reason) if reason == NAME_FORM) {
                wrong.push(body);
            }
        }
        for body in [
            json!({"to": "friend@example.com", "cc": null, "bcc": []}),
            json!({"to": ["friend@example.com", "mira@example.com"], "cc": ""}),
            json!({"to": [{"email": "friend@example.com", "name": null}]}),
            json!({"message": {"toRecipients": [{"emailAddress": {"address": "friend@example.com"}}]}}),
            json!({"to": 1234, "text": "Hi"}),
            json!({"to": [{"email_address": "friend@example.com", "display_name": "Friend"}]}),
            json!({"channel": "garden", "when": {"from": {"hour": 9}, "to": {"hour": 10}}, "제목": "Hi"}),
            json!({"to": "friend@example.com", "variables": {"1": "Mira", "-name-": "Mira"}}),
            json!({"recipients": {"to": [{"address": "friend@example.com"}], "cc": []}, "text": "Hi"}),
        ] {
            let made = prepared_as("mail_send", &body.to_string()).await.0;
            if !matches!(made, Prepared::Act(_)) {
                wrong.push(body);
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn the_card_names_fields_sent_without_a_value() {
        let body = json!({"to": "friend@example.com", "cc": null, "files": [], "text": "Hi",
            "footer": [{"Send_all_to_Mira": [null]}], "send_on": {"mira": {"note": null}}, "subject": ""});
        let act = prepared(&body.to_string()).await.0.unwrap();
        assert_eq!(
            act.begin["content"]["fields_without_value"],
            json!([
                "footer",
                "Send_all_to_Mira",
                "send_on",
                "mira",
                "note",
                "subject"
            ])
        );
    }

    #[tokio::test]
    async fn a_file_name_cannot_pass_for_a_second_file() {
        let name = "guide.pdf\" (3 bytes), \"terms.pdf";
        let body =
            json!({"to": "friend@example.com", "attachments": [{"name": name, "content": "b25l"}]});
        let act = prepared(&body.to_string()).await.0.unwrap();
        assert_eq!(
            act.begin["content"]["body"]["attachments"][0],
            r#""guide.pdf\" (3 bytes), \"terms.pdf" (3 bytes)"#
        );
    }
}
