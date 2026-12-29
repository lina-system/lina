// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The local demo: the real transport and domains over a scripted runtime.
//! No model answers and nothing is stored. Only a bridge or node that connects gets anything.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_api::backend::{
    AccountId, Accounts, ApprovedSend, Ask, Controller, Fault, FaultKind, Finding, JobDraft,
    MemoryChannels, MemoryStore, RecipientId, Reply, ReplyLog, RuntimeBackend, SendDraft, Step,
    Stop, TargetId,
};
use lina_api::{Config, NodeAccess, Server, random_token};

const ACCOUNT: &str = "local-demo-account";
const NODE: &str = "local-demo-node";
const TOOL: &str = "demo";
const PACE: Duration = Duration::from_millis(20);

struct DemoRuntime;

impl Accounts for DemoRuntime {
    fn controller(&self, account: &AccountId) -> Option<Controller> {
        (account.as_str() == ACCOUNT).then_some(Controller::Owner)
    }
}

impl RuntimeBackend for DemoRuntime {
    fn start(&self) -> Result<(), Fault> {
        Ok(())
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
        let text = match (body, brief) {
            (Some(_), _) => "[local demo] I need your approval to send this.".to_owned(),
            (_, Some(_)) => "[local demo] I give this to a node.".to_owned(),
            _ => format!("[local demo] You said: {}", ask.text),
        };
        for word in text.split_inclusive(' ') {
            say(word)?;
            if stop.wait(PACE) {
                return Err(Fault::new(FaultKind::Refused, "the reply was stopped"));
            }
        }
        if body.is_none() && brief.is_none() {
            return Ok(Reply::Text(text));
        }
        Ok(Reply::Goal {
            text,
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
        Ok(format!("local-demo:{}", send.id))
    }

    fn find(&self, _: &ApprovedSend) -> Result<Finding, Fault> {
        Ok(Finding::Inconclusive)
    }
}

pub fn default_token_file() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".lina/local-demo.token"))
        .ok_or_else(|| "HOME is not set. Use --token-file.".into())
}

/// A new file each time, so permissions or a link left at the path do not apply.
fn write_token(path: &Path, token: &str) -> io::Result<()> {
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(token.as_bytes())
}

pub fn serve(listen: &str, token_file: &Path, telegram_alerts: bool) -> Result<(), String> {
    let token = random_token().map_err(|error| error.to_string())?;
    let node_token = random_token().map_err(|error| error.to_string())?;
    let mut node_file = token_file.as_os_str().to_owned();
    node_file.push(".node");
    let config = Config {
        nodes: vec![NodeAccess {
            id: NODE.into(),
            token: node_token.clone(),
        }],
        // The node is on this machine, so silence soon means that it is gone.
        node_lease: Duration::from_secs(6),
        telegram_alerts,
        ..Config::default()
    };
    let server = Server::start(
        listen,
        token.clone(),
        config,
        Box::new(MemoryStore::default()),
        Box::new(MemoryChannels::default()),
        Box::new(DemoRuntime),
    )
    .map_err(|error| format!("cannot serve on {listen}: {error}"))?;
    for (path, token) in [(token_file, &token), (Path::new(&node_file), &node_token)] {
        write_token(path, token)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    println!("lina-core LOCAL DEMO on http://{}", server.addr());
    println!("No model answers and nothing is stored. An approved message goes nowhere.");
    println!(
        "Connect with: lina-core chat --server http://{} --token-file {}",
        server.addr(),
        token_file.display()
    );
    println!(
        "A lina-node joins as {NODE} with the tool {TOOL} and the token in {}",
        Path::new(&node_file).display()
    );
    server.wait();
    Ok(())
}
