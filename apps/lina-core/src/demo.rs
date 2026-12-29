// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The local demo: the real transport and domains over a scripted runtime.
//! No model answers. Only the access tokens persist.

use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_api::backend::{
    AccountId, Accounts, ApprovedSend, Ask, Controller, Evidence, Fault, FaultKind, Finding,
    Finished, JobDraft, MailDraft, MemoryChannels, MemoryStore, RecipientId, Reply, ReplyLog,
    RuntimeBackend, SearchQuery, SendDraft, Step, StepResult, Stop, TargetId,
};
use lina_api::client::Client;
use lina_api::{Config, NodeAccess, Secrets, Server};
use lina_mail::MailAccount;

use crate::config::FORGETS;
use crate::token::Token;

const ACCOUNT: &str = "local-demo-account";
const NODE: &str = "local-demo-node";
const TOOL: &str = "demo";
const PACE: Duration = Duration::from_millis(20);

struct DemoRuntime {
    /// Sends for real, but only what names this account.
    mail: Option<MailAccount>,
    /// What the core hides in its answers.
    secrets: Secrets,
}

impl DemoRuntime {
    fn mailbox(&self, send: &ApprovedSend) -> Option<&MailAccount> {
        let named = |mail: &&MailAccount| *mail.id() == send.act.account;
        self.mail.as_ref().filter(named)
    }

    /// The mail of `ADDRESS SUBJECT / BODY`, or what to answer instead.
    fn draft(&self, line: &str) -> Result<MailDraft, &'static str> {
        let mail = self.mail.as_ref();
        let mail = mail.ok_or("[local demo] There is no mail account. [mail] in the config of lina-core up names one.")?;
        let parts = || {
            let (address, rest) = line.split_once(' ')?;
            let (subject, body) = rest.split_once(" / ")?;
            let (subject, body) = (subject.trim(), body.trim());
            let (name, domain) = address.split_once('@')?;
            let written = [name, domain, subject, body]
                .iter()
                .all(|part| !part.is_empty());
            (written && !subject.contains(char::is_control)).then_some((address, subject, body))
        };
        let malformed = "[local demo] Write it as: mail ADDRESS SUBJECT / BODY";
        let (address, subject, body) = parts().ok_or(malformed)?;
        let whole = format!("{address}\n{subject}\n{body}");
        if [address, subject, body, &whole]
            .iter()
            .any(|text| self.secrets.hides(text))
        {
            return Err(
                "[local demo] I do not send this. It has something that LINA hides in every answer, so you could not see what you approve.",
            );
        }
        Ok(MailDraft {
            send: SendDraft {
                step: 1,
                account: mail.id().clone(),
                target: TargetId::new("mail").expect("valid target"),
                recipient: RecipientId::new(address).map_err(|_| malformed)?,
                body: body.to_owned(),
            },
            subject: subject.to_owned(),
            attachments: vec![],
        })
    }
}

/// What a model would look for when the person writes `find <words>` in the conversation.
fn wanted(ask: &Ask) -> Option<&str> {
    ask.text.strip_prefix("find ").map(str::trim)
}

fn answer(ask: &Ask) -> String {
    if ask.text.trim() == "report" {
        return match ask.reports.last() {
            Some(report) => format!("[local demo] The latest report: {}", report.text),
            None => "[local demo] There is no report yet.".into(),
        };
    }
    match &ask.found {
        None => format!("[local demo] You said: {}", ask.text),
        Some(Err(fault)) => format!("[local demo] I could not search: {fault}"),
        Some(Ok(found)) => {
            let mut text = format!("[local demo] I found {} messages.", found.messages.len());
            for message in &found.messages {
                let author = &message.author;
                let name = author.name.as_deref().unwrap_or(author.id.as_str());
                text.push_str(&format!("\n{name}: {}", message.body));
            }
            text
        }
    }
}

impl Accounts for DemoRuntime {
    fn controller(&self, account: &AccountId) -> Option<Controller> {
        let mail = self.mail.as_ref().is_some_and(|mail| mail.id() == account);
        (mail || account.as_str() == ACCOUNT).then_some(Controller::Owner)
    }
}

impl RuntimeBackend for DemoRuntime {
    fn start(&self) -> Result<(), Fault> {
        Ok(())
    }

    fn search(&self, ask: &Ask, _: &Stop) -> Result<Option<SearchQuery>, Fault> {
        Ok(wanted(ask).map(|words| SearchQuery {
            text: words.to_owned(),
            ..SearchQuery::default()
        }))
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        let mut seq = 0;
        let mut say = |piece: &str| {
            seq += 1;
            log.write(seq, piece)
        };
        if ask.text.trim() == "wait" {
            say("[local demo] Waiting until you stop me.")?;
            while !stop.wait(Duration::from_secs(1)) {}
            return Err(Fault::new(FaultKind::Refused, "the wait was stopped"));
        }
        let body = ask.text.strip_prefix("send ").map(str::trim);
        let brief = ask.text.strip_prefix("work ").map(str::trim);
        let mail = ask.text.strip_prefix("mail ").map(str::trim);
        let mail = mail.map(|line| self.draft(line));
        let text = match (&mail, body, brief) {
            (Some(Err(answer)), ..) => (*answer).to_owned(),
            (Some(Ok(_)), ..) | (_, Some(_), _) => {
                "[local demo] I need your approval to send this.".to_owned()
            }
            (.., Some(_)) => "[local demo] I give this to a node.".to_owned(),
            _ => answer(ask),
        };
        for word in text.split_inclusive(' ') {
            say(word)?;
            if stop.wait(PACE) {
                return Err(Fault::new(FaultKind::Refused, "the reply was stopped"));
            }
        }
        if let Some(Ok(mail)) = mail {
            return Ok(Reply::Mail {
                text,
                revises: None,
                steps: vec![Step::new(1)],
                sends: vec![mail],
                jobs: vec![],
            });
        }
        if body.is_none() && brief.is_none() {
            return Ok(Reply::Text(text));
        }
        Ok(Reply::Goal {
            text,
            revises: None,
            steps: vec![Step::new(1)],
            sends: Vec::from_iter(body.map(|body| SendDraft {
                step: 1,
                account: AccountId::new(ACCOUNT).expect("valid account"),
                target: TargetId::new("local-demo").expect("valid target"),
                recipient: RecipientId::new("nobody").expect("valid recipient"),
                body: body.to_owned(),
            })),
            jobs: Vec::from_iter(brief.map(|brief| JobDraft {
                step: 1,
                tool: TOOL.into(),
                brief: brief.to_owned(),
            })),
        })
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        match self.mailbox(send) {
            Some(mail) => mail.send(send),
            None => Ok(format!("local-demo:{}", send.id)),
        }
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        match self.mailbox(send) {
            Some(mail) => mail.find(send),
            None => Ok(Finding::Inconclusive),
        }
    }

    /// The demo's node returns only text, so an empty one is all it can find wrong.
    fn verify(&self, work: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        let empty = |result: &StepResult| matches!(result, StepResult::Job { report, .. } if report.trim().is_empty());
        Ok(if work.results.iter().any(empty) {
            Evidence::Missing
        } else {
            Evidence::Verified(format!("local-demo:{}", work.goal))
        })
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        Ok(true)
    }
}

pub fn default_token_file() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".lina/local-demo.token"))
        .ok_or_else(|| "HOME is not set. Use --token-file.".into())
}

// Server::start opens the socket before the runtime accepts requests.
fn wait_until_ready(server: &Server, token: &str) -> std::io::Result<()> {
    let client = Client::new(&format!("http://{}", server.addr()), token)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = client.call("GET", "/health/ready", None)?;
        if response.status == 200 {
            return Ok(());
        }
        if response.code() != Some("not_ready") || Instant::now() >= deadline {
            return Err(std::io::Error::other("local demo failed to become ready"));
        }
        std::thread::sleep(PACE);
    }
}

pub fn serve(listen: &str, token_file: &Path) -> Result<(), String> {
    let channels = MemoryChannels::default();
    start(listen, token_file, Secrets::default(), channels, None)?.wait();
    Ok(())
}

/// Returns once the demo is ready and its tokens are on disk.
pub fn start(
    listen: &str,
    token_file: &Path,
    secrets: Secrets,
    channels: MemoryChannels,
    mail: Option<MailAccount>,
) -> Result<Server, String> {
    let sender = mail.as_ref().map(|mail| mail.id().clone());
    let mut node_file = token_file.as_os_str().to_owned();
    node_file.push(".node");
    let token = Token::prepare(token_file)?;
    let node_token = Token::prepare(Path::new(&node_file))?;
    if token.value == node_token.value {
        return Err("the demo and node need distinct tokens".into());
    }
    let secrets = secrets.and([token.value.clone(), node_token.value.clone()]);
    let config = Config {
        nodes: vec![NodeAccess {
            id: NODE.into(),
            token: node_token.value.clone(),
        }],
        // The node is on this machine, so silence soon means that it is gone.
        node_lease: Duration::from_secs(6),
        secrets: secrets.clone(),
        ..Config::default()
    };
    let server = Server::start(
        listen,
        token.value.clone(),
        config,
        Box::new(MemoryStore::default()),
        Box::new(channels),
        Box::new(DemoRuntime { mail, secrets }),
    )
    .map_err(|error| format!("cannot serve on {listen}: {error}"))?;
    wait_until_ready(&server, &token.value).map_err(|error| error.to_string())?;
    token.publish()?;
    node_token.publish()?;
    println!("lina-core LOCAL DEMO on http://{}", server.addr());
    let sends = if sender.is_none() {
        " or real sends"
    } else {
        ""
    };
    println!("Psyche is not connected. Only tokens persist. No model answers{sends}.");
    println!(
        "Connect with: lina-core chat --server http://{} --token-file {}",
        server.addr(),
        token_file.display()
    );
    println!(
        "A lina-node joins as {NODE} with the tool {TOOL} and the token in {}",
        Path::new(&node_file).display()
    );
    if let Some(sender) = sender {
        println!("WARNING: an approved mail really goes out from {sender}. {FORGETS}.");
    }
    Ok(server)
}
