//! secrets: lists, adds, changes and archives one item of the install's vault (docs/design/secrets.md). Nothing it
//! returns holds a value: list gives titles and labels, and a write gives its data. A write's data is recorded with the
//! call, and in a goal's conversation it is also a tier 2 decision of the goal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools, terminal};
use crate::goal;
use crate::store::{AgentId, Store};
use crate::turn;
use crate::work::secrets::{Field, Secret, Secrets, SecretsError, Vault};
use crate::work::{self, Content, Decision, Notice, Origin, SecretAction, SecretBy, SecretUse};

/// A result is a list of titles or labels, a write's data, or one short refusal.
const BUDGET: usize = 8_000;

/// The length of a generated value.
const GENERATED: usize = 32;

const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The bytes at or above this are dropped, so every letter or digit is as likely as the next.
const UNBIASED: u8 = (256 - 256 % ALPHABET.len()) as u8;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Call {
    List { title: Option<String> },
    Add { title: String, fields: Vec<Input> },
    Change { title: String, field: Input },
    Archive { title: String },
}

/// One field of a write, with where its value comes from.
#[derive(Deserialize)]
struct Input {
    label: String,
    #[serde(flatten)]
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "lowercase")]
enum Source {
    Generate,
    File {
        path: String,
    },
    Text {
        text: String,
        #[serde(default)]
        concealed: bool,
    },
}

/// What a call reaches: the turn's agent and conversation, its scratch folder and the vault.
struct Scope {
    agent: AgentId,
    conversation: Uuid,
    scratch: PathBuf,
    store: Store,
    vault: Option<Arc<Vault>>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let scope = Arc::new(Scope {
        agent: needs.agent.clone(),
        conversation: needs.conversation,
        scratch: terminal::scratch(needs),
        store: needs.services.store.clone(),
        vault: needs.services.secrets.clone(),
    });
    let shared = scope.scratch.clone();
    tools.register(
        "secrets",
        Entry {
            description: "List, add, change or archive one item of this install's vault. list gives the titles of \
                the vault's items, or with a title the labels of that item's fields; nothing returns a value. Each \
                write names one item by its exact title: add makes an item with its fields, change sets one field of \
                an item, and archive moves an item to the vault's archive, from where the person restores it in the \
                vault's own app. A field takes its value from a source: generate makes a new random password or key; \
                file reads a file a command wrote in $TMPDIR, this conversation's scratch folder, such as a \
                credential a service gave, and removes it once stored; text stores the call's text as a plain field, \
                such as a user name or an address; text with concealed true stores a value the person typed in the \
                conversation and asked to have stored. A write's result is data: tell the person what was done in \
                your own words."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "change", "archive"], "description": "What to do"},
                    "title": {"type": "string", "description": "The item's exact title; for list, leave it out to list the titles"},
                    "fields": {"type": "array", "items": schema("One field of the item"), "description": "For add: the item's fields"},
                    "field": schema("For change: the one field to set")
                },
                "required": ["action"]
            }),
            step: Step::Other,
            preview: Box::new(|args| {
                let action = args["action"].as_str().unwrap_or_default();
                match args["title"].as_str() {
                    Some(title) => format!("{action} {title}"),
                    None => action.to_owned(),
                }
            }),
            sharing: Box::new(move |args| Sharing {
                paths: files(args, &shared),
                writes: args["action"] != "list",
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, call| {
                let scope = scope.clone();
                Box::pin(async move { run(&scope, args, &call).await })
            }),
        },
    );
}

/// The JSON schema of one field of a write.
fn schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "label": {"type": "string", "description": "The field's label"},
            "source": {"type": "string", "enum": ["generate", "file", "text"], "description": "Where the value comes from"},
            "path": {"type": "string", "description": "For file: the file's name in $TMPDIR"},
            "text": {"type": "string", "description": "For text: the value"},
            "concealed": {"type": "boolean", "description": "For text: true for a value the person typed and asked to have stored"}
        },
        "required": ["label", "source"]
    })
}

/// The scratch files the call's `file` sources name, so the call runs after a command of the same reply that writes
/// one.
fn files(args: &Value, scratch: &Path) -> Vec<PathBuf> {
    let fields = args["fields"].as_array().into_iter().flatten();
    fields
        .chain(Some(&args["field"]))
        .filter(|field| field["source"] == "file")
        .filter_map(|field| field["path"].as_str())
        .map(|path| scratch.join(path))
        .collect()
}

/// A write the call asks for, with the fields it sends.
enum Write {
    Add(Vec<Input>),
    Change(Input),
    Archive,
}

impl Write {
    fn action(&self) -> &'static str {
        match self {
            Write::Add(_) => "add",
            Write::Change(_) => "change",
            Write::Archive => "archive",
        }
    }

    fn labels(&self) -> Vec<String> {
        match self {
            Write::Add(inputs) => inputs.iter().map(|input| input.label.clone()).collect(),
            Write::Change(input) => vec![input.label.clone()],
            Write::Archive => Vec::new(),
        }
    }
}

async fn run(scope: &Scope, args: Value, call: &str) -> Value {
    let Some(vault) = scope.vault.as_deref() else {
        return json!({"error": SecretsError::Off.to_string()});
    };
    let parsed = match serde_json::from_value::<Call>(args) {
        Ok(parsed) => parsed,
        Err(error) => return json!({"error": format!("secrets arguments: {error}")}),
    };
    let (title, write) = match parsed {
        Call::List { title } => return list(vault, title).await,
        Call::Add { fields, .. } if fields.is_empty() => {
            return json!({"error": "add needs at least one field"});
        }
        Call::Add { title, fields } => (title, Write::Add(fields)),
        Call::Change { title, field } => (title, Write::Change(field)),
        Call::Archive { title } => (title, Write::Archive),
    };
    // The record refuses an empty title or label, and a row refused after the backend answered would leave a write
    // with no record.
    let (action, labels) = (write.action(), write.labels());
    if title.trim().is_empty() || labels.iter().any(|label| label.trim().is_empty()) {
        return json!({"error": "a write needs a title, and each of its fields a label"});
    }
    let mut files = Vec::new();
    let sent = match write {
        Write::Add(inputs) => {
            let fields = inputs
                .into_iter()
                .map(|input| field(input, &scope.scratch, &mut files))
                .collect::<Result<Vec<_>, _>>();
            match fields {
                Ok(fields) => vault.add(&title, fields).await,
                Err(refusal) => return json!({"error": refusal}),
            }
        }
        Write::Change(input) => match field(input, &scope.scratch, &mut files) {
            Ok(field) => vault.change(&title, field).await,
            Err(refusal) => return json!({"error": refusal}),
        },
        Write::Archive => vault.archive(&title).await,
    };
    let id = match sent {
        Ok(id) => id,
        Err(error) => return json!({"error": error.to_string()}),
    };
    for file in files {
        // The write was made, so its data stands; a file left behind is in the folder only this conversation writes.
        let _ = fs::remove_file(file);
    }
    let (data, uses) = match action {
        "archive" => (
            json!({"action": action, "title": title, "vault": vault.name(), "restorable": true}),
            vec![SecretAction::Archive],
        ),
        _ => (
            json!({"action": action, "title": title, "fields": labels, "vault": vault.name()}),
            labels
                .iter()
                .map(|label| match action {
                    "add" => SecretAction::Add(label),
                    _ => SecretAction::Change(label),
                })
                .collect(),
        ),
    };
    let recorded = scope
        .store
        .scoped(&scope.agent, async |transaction| {
            for action in uses {
                let row = SecretUse {
                    action,
                    title: &title,
                    item: &id,
                    vault: vault.name(),
                    by: SecretBy::Call {
                        conversation: scope.conversation,
                        call,
                    },
                };
                work::secret_use(transaction, row).await?;
            }
            if let Some(goal) = goal::of_conversation(transaction, scope.conversation).await? {
                let decision = Decision {
                    content: Content::Data(&data),
                    origin: Origin::Agent,
                    tier: Some(2),
                    todo: None,
                    message: None,
                };
                work::decision_add(transaction, goal.id, decision).await?;
                // In an app conversation the agent's reply tells the person; a goal's session has no reply to them.
                let notice = Notice::SecretWrite(&data);
                work::notice_add(transaction, &scope.agent, notice, Some(goal.id.0)).await?;
            }
            Ok(())
        })
        .await;
    match recorded {
        Ok(()) => data,
        Err(error) => json!({"error": turn::stored(error)}),
    }
}

/// The field `input` gives, its value read from its source. A `file` source's path joins `files`, to be removed once
/// the backend made the write.
fn field(input: Input, scratch: &Path, files: &mut Vec<PathBuf>) -> Result<Field, String> {
    let (value, concealed) = match input.source {
        Source::Generate => (generate(), true),
        Source::File { path } => {
            let (text, file) = read(&path, scratch)?;
            files.push(file);
            (text, true)
        }
        Source::Text { text, concealed } => (text, concealed),
    };
    Ok(Field {
        label: input.label,
        value: Secret::from(value),
        concealed,
    })
}

/// The text of the file `path` names in the scratch folder, less one line end, and where it is. A path that resolves
/// outside the folder is refused: this is what keeps the tool from reading or removing any other file.
fn read(path: &str, scratch: &Path) -> Result<(String, PathBuf), String> {
    let unreadable = |error| format!("could not read {path}: {error}");
    let folder = fs::canonicalize(scratch).map_err(unreadable)?;
    let file = fs::canonicalize(scratch.join(path)).map_err(unreadable)?;
    if !file.starts_with(&folder) {
        return Err(format!(
            "{path} is not in this conversation's scratch folder ($TMPDIR)"
        ));
    }
    let bytes = fs::read(&file).map_err(unreadable)?;
    let mut text = String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8 text"))?;
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    Ok((text, file))
}

/// The titles of the vault, or the labels of the one item titled `title`.
async fn list(vault: &Vault, title: Option<String>) -> Value {
    match (vault.list(title.as_deref()).await, title) {
        (Ok(labels), Some(title)) => json!({"title": title, "fields": labels}),
        (Ok(titles), None) => json!({"titles": titles}),
        (Err(error), _) => json!({"error": error.to_string()}),
    }
}

/// A new value of 32 letters and digits.
fn generate() -> String {
    let mut value = String::with_capacity(GENERATED);
    let mut bytes = [0u8; GENERATED * 2];
    while value.len() < GENERATED {
        getrandom::fill(&mut bytes).expect("the system random source");
        let unbiased = bytes.iter().filter(|byte| **byte < UNBIASED);
        let letters =
            unbiased.map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]));
        value.extend(letters.take(GENERATED - value.len()));
    }
    value
}

#[cfg(test)]
mod tests {
    use super::generate;

    #[test]
    fn a_generated_value_is_32_ascii_letters_and_digits() {
        let value = generate();

        assert_eq!(value.len(), 32);
        assert!(value.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    }
}
