// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The local demo: the real transport and domains over a scripted runtime.
//! No model answers. Only the access tokens persist.

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_api::backend::{
    AccountId, Accounts, ApprovedSend, Ask, Controller, Evidence, Fault, FaultKind, Finding,
    Finished, JobDraft, MailDraft, MemoryChannels, MemoryStore, RecipientId, Reply, ReplyLog,
    Research, RuntimeBackend, SearchQuery, SendDraft, Step, StepResult, Stop, TargetId, WebPage,
};
use lina_api::{Config, NodeAccess, Server};
use lina_mail::MailAccount;

use crate::config::FORGETS;
use crate::mail::Mailbox;
use crate::token::Token;
use crate::up;

const ACCOUNT: &str = "local-demo-account";
const NODE: &str = "local-demo-node";
const TOOL: &str = "demo";
/// Nobody reads it. The address is reserved for examples.
const PAGE: &str = "https://example.com/local-demo";
const PACE: Duration = Duration::from_millis(20);

struct DemoRuntime {
    /// Sends for real, but only what names this account.
    mail: Mailbox,
}

impl DemoRuntime {
    /// The mail of `ADDRESS SUBJECT / BODY`, or what to answer instead.
    fn draft(&self, line: &str) -> Result<MailDraft, &'static str> {
        let mail = self.mail.0.as_ref();
        let mail =
            mail.ok_or("[local demo] There is no mail account. [mail] in the config names one.")?;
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
        let mail = self.mail.of(account).is_some();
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

    /// Without a model only these words tell that a message belongs to the one before it.
    fn is_about(&self, _: &Ask, message: &str, _: &Stop) -> Result<bool, Fault> {
        let first = message.split_whitespace().next().unwrap_or_default();
        Ok(["no,", "also", "instead"].contains(&first.to_lowercase().as_str()))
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
        let looked_up = ask.text.strip_prefix("research ").map(str::trim);
        let mail = ask.text.strip_prefix("mail ").map(str::trim);
        let mail = mail.map(|line| self.draft(line));
        let text = match (&mail, body, brief) {
            (Some(Err(answer)), ..) => (*answer).to_owned(),
            (Some(Ok(_)), ..) | (_, Some(_), _) => {
                "[local demo] I need your approval to send this.".to_owned()
            }
            (.., Some(_)) => "[local demo] I give this to a node.".to_owned(),
            _ if looked_up.is_some() => "[local demo] I pretend to look this up.".to_owned(),
            _ => answer(ask),
        };
        for word in text.split_inclusive(' ') {
            say(word)?;
            if stop.wait(PACE) {
                return Err(Fault::new(FaultKind::Refused, "the reply was stopped"));
            }
        }
        if let Some(words) = looked_up {
            return Ok(Reply::Researched {
                text,
                revises: None,
                steps: vec![Step::new(1)],
                sends: vec![],
                research: Research {
                    step: 1,
                    workers: vec!["local-demo".into()],
                    brief: words.to_owned(),
                    report: format!(
                        "[local demo] This stands for what a worker says about: {words}"
                    ),
                    sources: vec![PAGE.into()],
                },
            });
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
        match self.mail.of(&send.act.account) {
            Some(mail) => mail.send(send),
            None => Ok(format!("local-demo:{}", send.id)),
        }
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.mail.find(send)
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

    fn pages(&self, research: &Research) -> Result<Vec<WebPage>, Fault> {
        Ok(vec![WebPage {
            url: PAGE.into(),
            text: format!(
                "[local demo] Nothing was read.\nThis stands for a page about: {}",
                research.brief
            ),
        }])
    }
}

pub fn default_token_file() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".lina/local-demo.token"))
        .ok_or_else(|| "HOME is not set. Use --token-file.".into())
}

pub fn serve(listen: &str, token_file: &Path) -> Result<(), String> {
    let channels = MemoryChannels::default();
    start(listen, token_file, channels, None)?.wait();
    Ok(())
}

/// Returns once the demo is ready and its tokens are on disk.
pub fn start(
    listen: &str,
    token_file: &Path,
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
    let config = Config {
        nodes: vec![NodeAccess {
            id: NODE.into(),
            token: node_token.value.clone(),
        }],
        // The node is on this machine, so silence soon means that it is gone.
        node_lease: Duration::from_secs(6),
        // Nobody waits for a demo that only repeats what was said.
        quiet: Duration::from_millis(500),
        ..Config::default()
    };
    let server = Server::start(
        listen,
        token.value.clone(),
        config,
        Box::new(MemoryStore::default()),
        Box::new(channels),
        Box::new(DemoRuntime {
            mail: Mailbox(mail),
        }),
    )
    .map_err(|error| format!("cannot serve on {listen}: {error}"))?;
    up::wait_until_ready(&server, &token.value, Duration::from_secs(5))?;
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
