// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The adapter against a mail server on this machine. No test may leave it with a second mail.

mod server;
mod tls;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lina_contract::digest::sha256;
use lina_contract::fault::{Fault, FaultKind};
use lina_contract::outward::id::{AccountId, AgentId, RecipientId, TargetId, TaskId};
use lina_contract::outward::{
    ActKind, ApprovedSend, ContentDigest, Finding, MailFile, OutwardAct, Voice,
};
use lina_contract::uuid::Uuid;

use self::server::{After, PASSWORD, Provider, Tls};
use self::tls::CA;
use crate::account::Encryption;
use crate::{Limits, MailAccount};

const OWNER: &str = "owner@example.com";
const LIMITS: Limits = Limits {
    prepare: Duration::from_secs(5),
    transfer: Duration::from_millis(500),
    lookup: Duration::from_secs(5),
};

/// A file in a new place, deleted at the end.
struct Private(PathBuf);

impl Private {
    fn new(text: &str, mode: u32) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lina-mail-{}-{n}", std::process::id()));
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        Self(path)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn serve(tls: Encryption) -> Provider {
    Provider::start(match tls {
        Encryption::Implicit => Tls::Implicit(tls::encrypt),
        Encryption::StartTls => Tls::Start(tls::encrypt),
        Encryption::None => Tls::None,
    })
}

fn settings(provider: &Provider, tls: Encryption) -> String {
    let (host, tls) = match tls {
        Encryption::Implicit => ("localhost", "implicit"),
        Encryption::StartTls => ("localhost", "starttls"),
        Encryption::None => ("127.0.0.1", "none"),
    };
    format!(
        r#"{{"sender": "{OWNER}", "username": "owner", "password": "{}",
            "smtp": {{"host": "{host}", "port": {}, "tls": "{tls}"}},
            "imap": {{"host": "{host}", "port": {}, "tls": "{tls}"}}}}"#,
        PASSWORD.replace('"', "\\\""),
        provider.smtp,
        provider.imap,
    )
}

fn open(text: &str) -> Result<MailAccount, String> {
    MailAccount::open(&Private::new(text, 0o600).0, LIMITS)
}

fn start() -> (Provider, MailAccount) {
    let provider = serve(Encryption::None);
    let account = open(&settings(&provider, Encryption::None)).unwrap();
    (provider, account)
}

fn file(name: &str, mime: &str, bytes: &[u8]) -> MailFile {
    MailFile {
        name: name.into(),
        mime: mime.into(),
        bytes: bytes.into(),
    }
}

/// A mail as the core hands it to an adapter once the owner approved it. The tests of
/// `apps/lina-core` cover the real core.
fn approved(subject: &str, body: &str, attachments: Vec<MailFile>) -> ApprovedSend {
    ApprovedSend {
        id: Uuid::random().unwrap(),
        act: OutwardAct {
            kind: ActKind::Send,
            task: TaskId::new("goal-1").unwrap(),
            agent: AgentId::new("lina").unwrap(),
            voice: Voice::Owner,
            account: AccountId::new(OWNER).unwrap(),
            target: TargetId::new("mail").unwrap(),
            recipients: [RecipientId::new("team@example.org").unwrap()].into(),
            subject: subject.into(),
            body: ContentDigest(sha256(body.as_bytes())),
            attachments: attachments.iter().map(MailFile::approved).collect(),
            material: None,
        },
        subject: subject.into(),
        body: body.into(),
        attachments,
        started_at: 0,
    }
}

fn outcome(result: Result<String, Fault>) -> FaultKind {
    result.expect_err("the mail must not count as sent").kind
}

fn received(provider: &Provider) -> usize {
    provider.with(|state| state.received.len())
}

#[test]
fn a_mail_goes_out_once_and_is_complete_when_it_is_stored_as_approved() {
    let (provider, account) = start();
    // The hard cases for a mail on its way: dots, long lines, other scripts, line ends, any bytes.
    let body = format!("안녕하세요.\n.\n..dots \n{}\n\nend", "긴 줄 ".repeat(400));
    let files = vec![
        file(
            "안내서 최종본 2026년 12월 아주 긴 이름의 파일.pdf",
            "application/pdf",
            &[0, 13, 10, 255],
        ),
        file("notes.txt", "text/plain", b"a\nb\r\nc\rd \n"),
        file("latin.csv", "text/csv", b"caf\xe9;1\n"),
        file("old.eml", "message/rfc822", b"Subject: x\r\n\r\nhi"),
        file("page \"1\".html", "text/html", b"<p>hi</p>"),
        file("empty", "application/octet-stream", b""),
    ];
    let mut send = approved(
        "안내서: 최종본 (2026) with a subject that is long enough to be folded twice over",
        &body,
        files,
    );
    send.act
        .recipients
        .insert(RecipientId::new("second@example.org").unwrap());

    assert_eq!(account.send(&send), Ok(send.message_id()));
    provider.with(|state| {
        assert_eq!(state.received.len(), 1);
        assert_eq!(
            state.recipients,
            ["RCPT TO:<second@example.org>", "RCPT TO:<team@example.org>"]
        );
        let mail = String::from_utf8(state.received[0].clone()).unwrap();
        assert!(mail.contains(&format!("Message-ID: {}\r\n", send.message_id())));
        // The folder and its mails stay as they were.
        let changes = |command: &&String| {
            ![
                "LOGIN",
                "LIST",
                "EXAMINE",
                "UID SEARCH",
                "UID FETCH",
                "LOGOUT",
            ]
            .iter()
            .any(|allowed| command.starts_with(allowed))
        };
        assert_eq!(state.imap_commands.iter().find(changes), None);
    });
}

#[test]
fn a_mail_that_is_not_as_approved_or_cannot_be_written_exactly_does_not_go_out() {
    let (provider, account) = start();
    let good = || {
        approved(
            "The guide",
            "Here it is.",
            vec![file("a.pdf", "application/pdf", b"abc")],
        )
    };
    type Change = fn(&mut ApprovedSend);
    let changes: [(&str, Change); 9] = [
        ("body", |send| send.body.push('!')),
        ("subject", |send| send.subject.push('!')),
        ("file", |send| send.attachments[0].bytes = (*b"x").into()),
        ("file name", |send| {
            send.attachments[0].name = "b.pdf".into()
        }),
        ("file type", |send| {
            send.attachments[0].mime = "text/html".into()
        }),
        ("no file", |send| send.attachments.clear()),
        ("account", |send| {
            send.act.account = AccountId::new("other@example.com").unwrap()
        }),
        ("no address", |send| {
            send.act.recipients = [RecipientId::new("team").unwrap()].into()
        }),
        ("no recipient", |send| send.act.recipients.clear()),
    ];
    for (what, change) in changes {
        let mut send = good();
        change(&mut send);
        assert_eq!(outcome(account.send(&send)), FaultKind::Refused, "{what}");
    }
    let mut send = good();
    for part in [
        &mut send.attachments[0].mime,
        &mut send.act.attachments[0].mime,
    ] {
        *part = "no type".into();
    }
    assert_eq!(outcome(account.send(&send)), FaultKind::Refused);
    provider.with(|state| assert_eq!((state.sign_ins, state.received.len()), (0, 0)));
}

#[test]
fn an_answer_that_is_lost_leaves_the_outcome_unknown_until_the_mail_is_found() {
    for after in [After::HangUp, After::Silence] {
        let (provider, account) = start();
        provider.with(|state| state.after = after);
        let send = approved("The guide", "Here it is.", vec![]);
        assert_eq!(outcome(account.send(&send)), FaultKind::OutcomeUnknown);
        assert_eq!(account.find(&send), Ok(Finding::Accepted));
        assert_eq!(received(&provider), 1);
    }
}

#[test]
fn a_mail_that_is_stored_late_is_found_by_a_later_lookup() {
    let (provider, account) = start();
    provider.with(|state| state.stores_nothing = true);
    let send = approved("The guide", "Here it is.", vec![]);
    assert_eq!(outcome(account.send(&send)), FaultKind::OutcomeUnknown);
    assert_eq!(account.find(&send), Ok(Finding::Inconclusive));
    provider.with(|state| state.sent = state.received.clone());
    assert_eq!(account.find(&send), Ok(Finding::Accepted));
    // Two copies: neither says which one the approval was for.
    provider.with(|state| state.sent.extend(state.received.clone()));
    assert_eq!(account.find(&send), Ok(Finding::Inconclusive));
    assert_eq!(received(&provider), 1);
}

#[test]
fn a_refusal_or_a_failure_before_the_content_means_not_sent() {
    let (provider, account) = start();
    let send = approved("The guide", "Here it is.", vec![]);
    let echo = "535 no: abcd \"efgh\" ijkl\r\n";
    for (at, answer, kind) in [
        ("RCPT", "550 no such user\r\n", FaultKind::Refused),
        ("RCPT", "451 later\r\n", FaultKind::Transient),
        ("MAIL", "553 not yours\r\n", FaultKind::Refused),
        ("AUTH", echo, FaultKind::Refused),
        ("DATA", "554 no\r\n", FaultKind::Refused),
        ("DATA", "250 what\r\n", FaultKind::Refused),
        // It hangs up.
        ("EHLO", "", FaultKind::Transient),
        ("AUTH", "", FaultKind::Transient),
        ("RCPT", "", FaultKind::Transient),
        ("DATA", "", FaultKind::Transient),
    ] {
        provider.with(|state| state.answer = Some((at, answer)));
        let fault = account.send(&send).unwrap_err();
        assert_eq!(fault.kind, kind, "{at} {answer}: {fault}");
        assert!(!fault.message.contains("efgh"), "{fault}");
    }
    provider.with(|state| state.answer = None);
    for (answer, kind) in [
        ("552 too big\r\n", FaultKind::Refused),
        ("452 full\r\n", FaultKind::Transient),
    ] {
        provider.with(|state| state.after = After::Refuse(answer));
        assert_eq!(outcome(account.send(&send)), kind, "{answer}");
    }
    assert_eq!(received(&provider), 0);

    let mut nobody = account;
    nobody.smtp.port = 1;
    assert_eq!(outcome(nobody.send(&send)), FaultKind::Transient);
}

#[test]
fn another_mail_never_completes_a_send() {
    let (provider, account) = start();
    provider.with(|state| state.stores_nothing = true);
    let send = approved("The guide", "Here it is.", vec![]);
    assert_eq!(outcome(account.send(&send)), FaultKind::OutcomeUnknown);
    let mail = provider.with(|state| String::from_utf8(state.received[0].clone()).unwrap());
    let id = send.id.to_string();
    let other = Uuid::random().unwrap().to_string();
    for (what, stored) in [
        ("the same subject", mail.replace(&id, &other)),
        ("a longer id", mail.replace(&id, &format!("x{id}"))),
        (
            "a longer domain",
            mail.replace("@lina.local", "@lina.local.example"),
        ),
        (
            "an id in other letters",
            mail.replace(&id, &id.to_uppercase())
                .replace("lina.local", "LINA.local"),
        ),
        ("another account", mail.replace(OWNER, "rival@example.com")),
        (
            "one more sender",
            mail.replace(OWNER, &format!("{OWNER}, rival@example.com")),
        ),
        (
            "one more sender line",
            format!("From: rival@example.com\r\n{mail}"),
        ),
    ] {
        assert_ne!(stored, mail, "{what}");
        provider.with(|state| state.sent = vec![stored.into_bytes()]);
        assert_eq!(account.find(&send), Ok(Finding::Inconclusive), "{what}");
    }
    // One that the search finds too does not hide the right one.
    let longer = mail.replace(&id, &format!("x{id}"));
    provider.with(|state| state.sent = vec![longer.into_bytes(), mail.into_bytes()]);
    assert_eq!(account.find(&send), Ok(Finding::Accepted));

    let mut elsewhere = send;
    elsewhere.act.account = AccountId::new("other@example.com").unwrap();
    assert_eq!(account.find(&elsewhere), Ok(Finding::Inconclusive));
    assert_eq!(received(&provider), 1);
}

#[test]
fn a_mail_with_the_same_id_and_other_content_is_altered() {
    // `abc` and `abd` in Base64.
    type Change = fn(String) -> String;
    let changes: [(&str, Change); 7] = [
        ("other bytes", |mail| mail.replace("YWJj", "YWJk")),
        ("another type", |mail| {
            mail.replace("application/pdf", "application/zip")
        }),
        ("another file name", |mail| mail.replace("a.pdf", "b.pdf")),
        ("another body", |mail| {
            mail.replace("Here it is.", "Here it was.")
        }),
        ("another subject", |mail| {
            mail.replace("The guide", "A guide")
        }),
        ("another recipient", |mail| mail.replace("team@", "rival@")),
        ("one more recipient", |mail| {
            format!("Cc: rival@example.org\r\n{mail}")
        }),
    ];
    for (what, change) in changes {
        let (provider, account) = start();
        provider.with(|state| state.change = Some(change));
        let files = vec![file("a.pdf", "application/pdf", b"abc")];
        let send = approved("The guide", "Here it is.", files);
        assert_eq!(
            outcome(account.send(&send)),
            FaultKind::OutcomeUnknown,
            "{what}"
        );
        assert_eq!(account.find(&send), Ok(Finding::Altered), "{what}");
        assert_eq!(received(&provider), 1);
    }
}

#[test]
fn a_part_that_a_server_added_is_altered_and_another_encoding_is_not() {
    let (provider, account) = start();
    let send = approved("The guide", "Here it is.", vec![]);
    assert!(account.send(&send).is_ok());
    let id = send.message_id();
    let head = format!(
        "From: Owner <{OWNER}>\r\nTo: team@EXAMPLE.org\r\nMessage-Id:\r\n {id}\r\nSubject: The\r\n guide\r\n"
    );
    let text = "Content-Type: text/plain\r\n\r\nHere it is.\r\n";
    let html = "Content-Type: text/html\r\n\r\n<p>Buy this</p>\r\n";
    let two = |kind: &str| {
        format!(
            "{head}Content-Type: multipart/{kind}; boundary=b\r\n\r\n--b\r\n{text}--b\r\n{html}--b--\r\n"
        )
    };
    for (stored, finding) in [
        (format!("{head}{text}"), Finding::Accepted),
        (
            format!("{head}Content-Transfer-Encoding: base64\r\n\r\nSGVyZSBpdCBpcy4=\r\n"),
            Finding::Accepted,
        ),
        (
            format!(
                "{head}{}",
                text.replace("text/plain", "TEXT/PLAIN; charset=utf-8")
            ),
            Finding::Accepted,
        ),
        // The same characters, but shown in another way.
        (
            format!("{head}{}", text.replace("text/plain", "text/html")),
            Finding::Altered,
        ),
        (
            format!("{head}{}", text.replace("text/plain", "text/enriched")),
            Finding::Altered,
        ),
        (
            format!("Subject: Another\r\n{head}{text}"),
            Finding::Altered,
        ),
        (
            format!("Message-ID: <x@example.com>\r\n{head}{text}"),
            Finding::Inconclusive,
        ),
        (two("alternative"), Finding::Altered),
        (two("mixed"), Finding::Altered),
        (format!("{head}\r\n"), Finding::Altered),
    ] {
        provider.with(|state| state.sent = vec![stored.clone().into_bytes()]);
        assert_eq!(account.find(&send), Ok(finding), "{stored}");
    }
    assert_eq!(received(&provider), 1);
}

#[test]
fn a_lookup_that_fails_says_nothing_about_the_send() {
    let (provider, mut account) = start();
    let send = approved("The guide", "Here it is.", vec![]);
    account.sent_folder = Some("Missing".into());
    assert_eq!(outcome(account.send(&send)), FaultKind::OutcomeUnknown);
    assert_eq!(account.find(&send).unwrap_err().kind, FaultKind::Refused);
    account.sent_folder = Some("Other".into());
    assert_eq!(account.find(&send), Ok(Finding::Accepted));
    account.password = "wrong secret".into();
    let fault = account.find(&send).unwrap_err();
    assert_eq!(fault.kind, FaultKind::Refused);
    assert!(!fault.message.contains("wrong"), "{fault}");
    account.imap.port = 1;
    assert_eq!(account.find(&send).unwrap_err().kind, FaultKind::Transient);
    assert_eq!(received(&provider), 1);
}

#[test]
fn a_server_is_trusted_only_with_a_certificate_for_its_name() {
    for tls in [Encryption::Implicit, Encryption::StartTls] {
        let provider = serve(tls);
        let mut account = open(&settings(&provider, tls)).unwrap();
        let send = approved("The guide", "Here it is.", vec![]);
        let refused = |account: &MailAccount| {
            assert_eq!(outcome(account.send(&send)), FaultKind::Transient);
            assert_eq!(account.find(&send).unwrap_err().kind, FaultKind::Transient);
            provider.with(|state| {
                assert_eq!((state.sign_ins, state.received.len()), (0, 0));
                assert!(!state.imap_commands.iter().any(|c| c.starts_with("LOGIN")));
            });
        };
        refused(&account);
        account.extra_root = Some(CA.into());
        for host in [&mut account.smtp, &mut account.imap] {
            host.name = "127.0.0.1".into();
        }
        refused(&account);
        for host in [&mut account.smtp, &mut account.imap] {
            host.name = "localhost".into();
        }
        assert_eq!(account.send(&send), Ok(send.message_id()));
        assert_eq!(received(&provider), 1);
    }
}

#[test]
fn an_account_file_that_others_can_reach_or_that_is_damaged_is_refused_without_showing_it() {
    let provider = serve(Encryption::None);
    let good = settings(&provider, Encryption::None);
    for mode in [0o640, 0o604, 0o620, 0o700, 0o666, 0o4600] {
        let error = MailAccount::open(&Private::new(&good, mode).0, LIMITS).unwrap_err();
        assert!(error.contains(&format!("{mode:04o}")), "{error}");
        assert!(!error.contains("efgh"), "{error}");
    }
    assert!(MailAccount::open(&std::env::temp_dir(), LIMITS).is_err());
    for (what, text) in [
        ("cut", good[..good.len() - 1].to_owned()),
        ("empty", String::new()),
        ("no object", "[]".into()),
        ("too long", format!("{good}{}", " ".repeat(70_000))),
        ("unknown field", good.replace("\"username\"", "\"efgh\"")),
        ("twice", good.replacen('{', "{\"password\": \"efgh\", ", 1)),
        ("two lines", good.replace("abcd", "abcd\\n")),
        (
            "no mail address",
            good.replace(OWNER, "Owner <owner@example.com>"),
        ),
        (
            "plain text elsewhere",
            good.replace("127.0.0.1", "192.0.2.1"),
        ),
        (
            "plain text to a name",
            good.replace("127.0.0.1", "localhost"),
        ),
        ("no such mode", good.replace("none", "maybe")),
        ("port", good.replace(&provider.smtp.to_string(), "70000")),
    ] {
        assert_ne!(text, good, "{what}");
        let error = open(&text).expect_err(what);
        assert!(!error.contains("efgh"), "{what}: {error}");
    }
    let account = open(&good).unwrap();
    assert_eq!(format!("{account:?}"), format!("MailAccount({OWNER})"));
}
