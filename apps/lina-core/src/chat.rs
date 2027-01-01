// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A conversation with Lina on standard input and output.

use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lina_api::backend::Uuid;
use lina_api::client::{Client, Response, Sent};
use lina_api::json::Json;
use lina_api::{Commands, MESSENGER_HELP};

const AGENT: &str = "lina";
const PAUSE: Duration = Duration::from_secs(1);
const TRIES: usize = 5;
const HISTORY: usize = 20;
const HELP: &str = "Type a message, or:
  /stop         stop the reply
  /edit TEXT    correct your last message
  /approvals    show what waits for your approval
  /approve N    approve number N of that list
  /reject N     reject number N of that list
  /goals        show the active goals
  /history      show the latest messages, also those from Telegram
  /quit         leave

Messengers:";

/// Text from a model or a message must not drive the terminal.
fn say(text: &str) {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let mut out = io::stdout().lock();
    // Nobody reads any more when this fails, and standard input ends the loop.
    let _ = writeln!(out, "{clean}").and_then(|()| out.flush());
}

fn refused(response: &Response) -> String {
    let field = |name| response.body.text_at(&["error", name]).unwrap_or("unknown");
    format!("! {} ({})", field("message"), field("code"))
}

struct Approval {
    id: String,
    target: String,
}

pub fn run(server: &str, token_file: &Path) -> Result<(), String> {
    let token = std::fs::read_to_string(token_file)
        .map_err(|error| format!("cannot read {}: {error}", token_file.display()))?;
    let client = Client::new(server, token.trim()).map_err(|error| error.to_string())?;
    let first = client
        .history(AGENT)
        .map_err(|error| format!("cannot reach {server}: {error}"))?;
    if first.status != 200 {
        return Err(refused(&first));
    }
    say(&format!("Connected to {server}. /help lists the commands."));
    let news = client.clone();
    thread::spawn(move || follow(&news));

    let mut last: Option<String> = None;
    let mut approvals = vec![];
    let mut messengers = Commands::default();
    let mut replies: Vec<JoinHandle<()>> = vec![];
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        let line = line.trim();
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match command {
            "" => {}
            "/quit" => return Ok(()),
            "/help" => say(&format!("{HELP}\n{MESSENGER_HELP}")),
            "/stop" => match &last {
                Some(message) => report(client.stop(AGENT, message), |_| {
                    say("Asked Lina to stop.");
                }),
                None => say("Nothing to stop."),
            },
            "/edit" if rest.is_empty() => say("Write the corrected message after /edit."),
            "/edit" => match last.clone() {
                Some(old) => last = send(&client, rest, Some(old), &mut replies).or(last),
                None => say("There is no message to correct."),
            },
            "/approvals" => report(open_approvals(&client), |body| {
                approvals = list_approvals(body);
            }),
            "/approve" | "/reject" => {
                // Only a listed number, so the person decides on what they have read.
                let chosen: Option<&Approval> = rest
                    .parse::<usize>()
                    .ok()
                    .and_then(|number| approvals.get(number.checked_sub(1)?));
                match chosen {
                    Some(approval) => report(
                        client.answer(&approval.id, &command[1..], &approval.target),
                        show_answer,
                    ),
                    None => say("Use a number from /approvals."),
                }
            }
            "/history" => report(client.history(AGENT), show_history),
            "/goals" => report(client.items("kind=goal&final=false"), show_goals),
            _ if command.starts_with('/') => {
                let answer = messengers.run(line, |method, path, body| {
                    match client.call(method, path, body) {
                        Ok(response) if response.status < 300 => Ok(response.body),
                        Ok(response) => Err(refused(&response)),
                        Err(error) => Err(format!("! No answer from the server: {error}")),
                    }
                });
                say(&answer.unwrap_or_else(|| "Unknown command. /help lists the commands.".into()));
            }
            _ => last = send(&client, line, None, &mut replies).or(last),
        }
    }
    // Piped input ends before the answer has come.
    for reply in replies {
        let _ = reply.join();
    }
    Ok(())
}

fn report(result: io::Result<Response>, show: impl FnOnce(&Json)) {
    match result {
        Ok(response) if response.status < 300 => show(&response.body),
        Ok(response) => say(&refused(&response)),
        Err(error) => say(&format!("! No answer from the server: {error}")),
    }
}

/// Returns the message id once the server took it, so the next line cannot overtake
/// it. The reply prints from its own thread, which keeps `/stop` usable.
fn send(
    client: &Client,
    text: &str,
    corrects: Option<String>,
    replies: &mut Vec<JoinHandle<()>>,
) -> Option<String> {
    let id = match Uuid::random() {
        Ok(id) => id,
        Err(error) => {
            say(&format!("! Not sent: {error}"));
            return None;
        }
    };
    let (client, text) = (client.clone(), text.to_owned());
    let (taken, answer) = channel();
    replies.retain(|reply| !reply.is_finished());
    replies.push(thread::spawn(move || {
        converse(&client, &id.to_string(), &text, corrects.as_deref(), &taken);
    }));
    // Without an answer the thread ends, and has said why.
    answer.recv().ok()?;
    Some(format!("agent:{AGENT}:{}", id.simple()))
}

/// Repeats the same id after a lost connection. The server takes an id once.
fn converse(client: &Client, id: &str, text: &str, corrects: Option<&str>, taken: &Sender<()>) {
    let mut problem = String::new();
    for _ in 0..TRIES {
        let mut duplicate = false;
        let mut stopped = false;
        let sent = client.talk(AGENT, id, text, corrects, |event, data| match event {
            "talk.started" => {
                let delivery = data.text_at(&["delivery"]);
                duplicate = delivery == Some("duplicate");
                if delivery == Some("steered") {
                    say("(One reply answers this together with your message before it.)");
                }
                // A repeat tells it again, when nobody waits any more.
                let _ = taken.send(());
            }
            "run.started" => say("(Lina is replying. /stop ends it.)"),
            "assistant.completed" => {
                say(&format!(
                    "lina> {}",
                    data.text_at(&["content"]).unwrap_or_default()
                ));
            }
            "run.cancelled" => stopped = true,
            "error" => say(&format!(
                "! The reply failed: {} ({})",
                data.text_at(&["message"]).unwrap_or("no reason given"),
                data.text_at(&["fault"]).unwrap_or("unknown")
            )),
            _ => {}
        });
        match sent {
            Ok(Sent::Streamed) if duplicate => match settled(client, id) {
                Ok(()) => return,
                Err(error) => problem = error,
            },
            Ok(Sent::Streamed) => {
                if stopped {
                    // The history knows what still counts of the reply.
                    if let Ok((_, Some(kept))) = shown(client, id) {
                        say(&format!("lina> {kept}"));
                    }
                    say("(stopped)");
                }
                return;
            }
            Ok(Sent::Refused(response)) if response.status != 503 => {
                return say(&refused(&response));
            }
            Ok(Sent::Refused(response)) => problem = refused(&response),
            Err(error) => problem = error.to_string(),
        }
        thread::sleep(PAUSE);
    }
    say(&format!(
        "! It is unknown whether Lina got this message: {problem}"
    ));
}

/// The stream of a repeated message has no reply. The history has it once it ended.
fn settled(client: &Client, id: &str) -> Result<(), String> {
    loop {
        let (state, answer) = shown(client, id)?;
        match &*state {
            "queued" | "running" => thread::sleep(PAUSE),
            "complete" => {
                say(&format!("lina> {}", answer.unwrap_or_default()));
                return Ok(());
            }
            _ => {
                say(&format!("(the reply ended: {state})"));
                return Ok(());
            }
        }
    }
}

/// The state of a message and the reply to it in the history.
fn shown(client: &Client, id: &str) -> Result<(String, Option<String>), String> {
    let history = client.history(AGENT).map_err(|error| error.to_string())?;
    if history.status != 200 {
        return Err(refused(&history));
    }
    let messages = history.body.get("messages");
    let messages = messages.map(Json::list).unwrap_or_default();
    let own = Uuid::parse(id).map(|id| format!("agent:{AGENT}:{}", id.simple()));
    let own = messages
        .iter()
        .find(|message| message.text_at(&["id"]) == own.as_deref())
        .ok_or("the server does not know this message")?;
    // The reply can be the one to another message, which this one joined.
    let turn = own.text_at(&["turn_id"]);
    let answer = messages.iter().find(|message| {
        message.text_at(&["turn_id"]) == turn && message.text_at(&["role"]) == Some("assistant")
    });
    let answer = answer.and_then(|message| message.text_at(&["content"]));
    let state = own.text_at(&["state"]).unwrap_or_default();
    Ok((state.to_owned(), answer.map(str::to_owned)))
}

fn open_approvals(client: &Client) -> io::Result<Response> {
    client.items("kind=todo&on_person=true")
}

fn list_approvals(body: &Json) -> Vec<Approval> {
    let items = body.get("items").map(Json::list).unwrap_or_default();
    let mut listed = vec![];
    for item in items {
        let approval = |path: &[&str]| {
            item.text_at(&[&["todo", "approval"], path].concat())
                .unwrap_or_default()
        };
        let Some(id) = item.text_at(&["id"]) else {
            continue;
        };
        // A to-do of the owner's own asks for nothing.
        if item.text_at(&["todo", "opened_by"]) == Some("person") {
            continue;
        }
        listed.push(Approval {
            id: id.to_owned(),
            target: approval(&["target"]).to_owned(),
        });
        say(&format!("{}. {}", listed.len(), describe(item)));
    }
    if listed.is_empty() {
        say("Nothing waits for your approval.");
    }
    listed
}

/// Whether the item asks if an earlier message went out. Nothing is sent, whatever the answer.
fn is_question(item: &Json) -> bool {
    item.text_at(&["todo", "approval", "data", "body"])
        .is_none()
}

/// All that the person has to read before they approve.
fn describe(item: &Json) -> String {
    let approval = |path: &[&str]| item.text_at(&[&["todo", "approval"], path].concat());
    if is_question(item) {
        let title = item.text_at(&["title"]).unwrap_or_default();
        let text = approval(&["words", "text"]).unwrap_or_default();
        return format!("{title}\n   {text}");
    }
    let field = |path: &[&str]| approval(path).unwrap_or_default();
    let mut shown = format!(
        "Send from {} to {}\n",
        field(&["data", "account"]),
        field(&["target"])
    );
    if let Some(subject) = approval(&["data", "subject"]) {
        shown.push_str(&format!("   Subject: {subject}\n"));
    }
    shown + &format!("   \"{}\"", field(&["data", "body"]))
}

fn show_answer(body: &Json) {
    let item = body.get("items").and_then(|items| items.list().first());
    let field = |path: &[&str]| item.and_then(|item| item.text_at(path)).unwrap_or_default();
    if item.is_some_and(is_question) {
        return say("Your answer is kept. Nothing was sent now.");
    }
    match (field(&["todo", "answer"]), field(&["line"])) {
        ("reject", _) => say("Rejected. Nothing was sent."),
        (_, "") => say("Approved and sent."),
        (_, line) => say(&format!("! {line}")),
    }
}

fn show_history(body: &Json) {
    let messages = body.get("messages").map(Json::list).unwrap_or_default();
    for message in &messages[messages.len().saturating_sub(HISTORY)..] {
        let who = match message.text_at(&["role"]) {
            Some("user") => "you",
            _ => AGENT,
        };
        let text = message.text_at(&["content"]).unwrap_or_default();
        say(&format!("[{who}] {text}"));
    }
    if messages.is_empty() {
        say("No messages yet.");
    }
}

fn show_goals(body: &Json) {
    let items = body.get("items").map(Json::list).unwrap_or_default();
    for item in items {
        let count = |name| {
            item.get("goal")
                .and_then(|goal| goal.get(name))
                .map_or("?".into(), Json::to_string)
        };
        say(&format!(
            "- {} [{}] {}/{} steps verified",
            item.text_at(&["title"]).unwrap_or_default(),
            item.text_at(&["state"]).unwrap_or_default(),
            count("tasks_verified"),
            count("tasks_planned"),
        ));
    }
    if items.is_empty() {
        say("No active goals.");
    }
}

/// Tells about new approvals, and continues after its cursor when the stream breaks.
fn follow(client: &Client) {
    let mut cursor: Option<String> = None;
    let mut told = HashSet::new();
    let mut lost = false;
    loop {
        if let Ok(changes) = client.events(cursor.as_deref()) {
            if lost {
                say("(connected again)");
            }
            lost = false;
            for change in changes {
                let Ok(change) = change else {
                    break;
                };
                let first = cursor.is_none();
                cursor = change.text_at(&["cursor"]).map(str::to_owned);
                let goals = change.get("events").is_some_and(|events| {
                    events
                        .list()
                        .iter()
                        .any(|event| event.text_at(&["source"]) == Some("goals"))
                });
                if (first || goals || change.get("resync").is_some())
                    && let Ok(open) = open_approvals(client)
                {
                    let items = open.body.get("items").map(Json::list).unwrap_or_default();
                    let ids = items.iter().filter_map(|item| item.text_at(&["id"]));
                    if ids.filter(|id| told.insert((*id).to_owned())).count() > 0 {
                        say("(Something waits for your approval. /approvals shows it.)");
                    }
                }
            }
        }
        if !lost {
            say("(connection lost, trying again)");
        }
        lost = true;
        thread::sleep(PAUSE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_about_a_lost_answer_does_not_look_like_a_new_send() {
        let question = r#"{"title": "Was the message to mail: a@example sent?",
            "todo": {"approval": {"target": "mail: a@example", "words": {"text": "Approve only if you found it."}}}}"#;
        let shown = describe(&Json::parse(question).unwrap());
        assert_eq!(
            shown,
            "Was the message to mail: a@example sent?\n   Approve only if you found it."
        );
    }
}
