//! secrets: lists, adds, changes, archives, deletes and shares one item of the install's vault
//! (docs/design/secrets.md). Nothing it returns holds a value: list gives titles and labels, and a write gives its
//! data. A write's data is recorded with the call, and in a goal's conversation it is also a tier 2 decision of the
//! goal. A delete and a share always ask the person first, with a code and data and no words of the core.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::ask::Question;
use crate::goal;
use crate::store::{self, AgentId, Store};
use crate::work::secrets::{Field, Secret, Secrets, SecretsError, Vault};
use crate::work::{self, Content, Decision, Notice, Origin, SecretAction, SecretBy, SecretUse};

/// A result is a list of titles or labels, a write's data, or one short refusal.
const BUDGET: usize = 8_000;

/// The length of a generated value.
const GENERATED: usize = 32;

const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The bytes at or above this are dropped, so every letter or digit is as likely as the next.
const UNBIASED: u8 = (256 - 256 % ALPHABET.len()) as u8;

/// How long a share's link opens when the call names no time: 7 days, in seconds.
const WEEK: u64 = 7 * 24 * 60 * 60;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Call {
    List { title: Option<String> },
    Add { title: String, fields: Vec<Input> },
    Change { title: String, field: Input },
    Archive { title: String },
    Delete { title: String },
    Share(Share),
}

#[derive(Deserialize)]
struct Share {
    title: String,
    addresses: Vec<String>,
    #[serde(default = "week")]
    expires_in: u64,
    #[serde(default)]
    once: bool,
}

fn week() -> u64 {
    WEEK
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

/// The conversation's scratch folder in the LINA home `home`: where a `file` source is read from, and the `TMPDIR` of
/// a command of the conversation's turn on the engine (crate::talk::run).
pub(crate) fn scratch(home: &Path, conversation: Uuid) -> PathBuf {
    home.join("scratch").join(conversation.to_string())
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let scope = Arc::new(Scope {
        agent: needs.agent.clone(),
        conversation: needs.conversation,
        scratch: scratch(&needs.services.home, needs.conversation),
        store: needs.services.store.clone(),
        vault: needs.services.secrets.clone(),
    });
    let shared = scope.scratch.clone();
    let asked = scope.vault.clone();
    tools.register(
        "secrets",
        Entry {
            description: "List, add, change, archive, delete or share one item of this install's vault. list gives \
                the titles of the vault's items, or with a title the labels of that item's fields; nothing returns a \
                value. Each write names one item by its exact title: add makes an item with its fields, change sets \
                one field of an item, and archive moves an item to the vault's archive, from where the person restores \
                it in the vault's own app. delete and share ask the person first: delete moves an item to the vault's \
                Recently Deleted, gone after 30 days; share gives a link to a copy of the item that opens only for the \
                addresses named, for expires_in seconds (7 days unless given), and with once true for one view; give \
                the link to the person, who sends it. A field takes its value from a source: generate makes a new random password or key; \
                file reads a file a command wrote in $TMPDIR, this conversation's scratch folder, such as a \
                credential a service gave, and removes it once stored; text stores the call's text as a plain field, \
                such as a user name or an address; text with concealed true stores a value the person typed in the \
                conversation and asked to have stored. A write's result is data: tell the person what was done in \
                your own words."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "change", "archive", "delete", "share"], "description": "What to do"},
                    "title": {"type": "string", "description": "The item's exact title; for list, leave it out to list the titles"},
                    "fields": {"type": "array", "items": schema("One field of the item"), "description": "For add: the item's fields"},
                    "field": schema("For change: the one field to set"),
                    "addresses": {"type": "array", "items": {"type": "string"}, "description": "For share: the email addresses the link opens for, at least one"},
                    "expires_in": {"type": "integer", "description": "For share: how long the link opens, in seconds; 7 days unless given"},
                    "once": {"type": "boolean", "description": "For share: true for a link that opens once"}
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
            ask: Box::new(move |args| question(args, asked.as_deref()?)),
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

/// The approval a delete or a share asks before it runs: its code as the summary, and its data. The call's title is
/// the target. Any other call, and one the body refuses before it reaches the vault, asks nothing.
fn question(args: &Value, vault: &Vault) -> Option<Question> {
    let (code, data) = match parse(args.clone()).ok()? {
        Call::Delete { title } => (
            "secret_delete",
            json!({"title": title, "vault": vault.name()}),
        ),
        Call::Share(share) => (
            "secret_share",
            json!({
                "title": share.title,
                "vault": vault.name(),
                "addresses": share.addresses,
                "expires_in": share.expires_in,
                "once": share.once,
            }),
        ),
        _ => return None,
    };
    Some(Question::Approval {
        target: data["title"].as_str()?.to_owned(),
        summary: code.to_owned(),
        code: Some(code),
        data: Some(data),
    })
}

/// The call, or what refuses it before the vault is reached. The body and the approval read the call through this one
/// reading, so no delete or share reaches the vault that was not asked.
fn parse(args: Value) -> Result<Call, String> {
    let call = serde_json::from_value::<Call>(args)
        .map_err(|error| format!("secrets arguments: {error}"))?;
    // The record refuses an empty title or label, and a row refused after the backend answered would leave a write
    // with no record.
    let (title, labels) = match &call {
        Call::List { .. } => return Ok(call),
        Call::Add { fields, .. } if fields.is_empty() => {
            return Err("add needs at least one field".to_owned());
        }
        Call::Add { title, fields } => (title, fields.iter().collect()),
        Call::Change { title, field } => (title, vec![field]),
        Call::Archive { title } | Call::Delete { title } => (title, Vec::new()),
        Call::Share(share) => {
            if share.addresses.is_empty() || share.addresses.iter().any(|a| a.trim().is_empty()) {
                return Err("share needs at least one address, and no empty one".to_owned());
            }
            (&share.title, Vec::new())
        }
    };
    if title.trim().is_empty() || labels.iter().any(|input| input.label.trim().is_empty()) {
        return Err("a write needs a title, and each of its fields a label".to_owned());
    }
    Ok(call)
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
    let (title, write) = match parse(args) {
        Err(refusal) => return json!({"error": refusal}),
        Ok(Call::List { title }) => return list(vault, title).await,
        Ok(Call::Delete { title }) => return delete(scope, vault, title, call).await,
        Ok(Call::Share(share)) => return share_item(scope, vault, share, call).await,
        Ok(Call::Add { title, fields }) => (title, Write::Add(fields)),
        Ok(Call::Change { title, field }) => (title, Write::Change(field)),
        Ok(Call::Archive { title }) => (title, Write::Archive),
    };
    let (action, labels) = (write.action(), write.labels());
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
    let recorded = record(scope, vault, &title, &id, uses, call, Some(&data)).await;
    match recorded {
        Ok(()) => data,
        Err(error) => json!({"error": store::stored(error)}),
    }
}

/// Deletes the item the person said yes to deleting, and records it.
async fn delete(scope: &Scope, vault: &Vault, title: String, call: &str) -> Value {
    let id = match vault.delete(&title).await {
        Ok(id) => id,
        Err(error) => return json!({"error": error.to_string()}),
    };
    let uses = vec![SecretAction::Delete];
    match record(scope, vault, &title, &id, uses, call, None).await {
        Ok(()) => json!({"action": "delete", "title": title, "vault": vault.name()}),
        Err(error) => json!({"error": store::stored(error)}),
    }
}

/// Makes the link the person said yes to, and records it with its addresses.
async fn share_item(scope: &Scope, vault: &Vault, share: Share, call: &str) -> Value {
    let expires = Duration::from_secs(share.expires_in);
    let (id, link) = match vault
        .share(&share.title, &share.addresses, expires, share.once)
        .await
    {
        Ok(shared) => shared,
        Err(error) => return json!({"error": error.to_string()}),
    };
    let uses = vec![SecretAction::Share(&share.addresses)];
    match record(scope, vault, &share.title, &id, uses, call, None).await {
        Ok(()) => json!({"action": "share", "title": share.title, "link": link}),
        Err(error) => json!({"error": store::stored(error)}),
    }
}

/// Writes the rows of the record for a write the backend made, and in a goal's conversation `decision` as a tier 2
/// decision of the goal and as a notice, in one transaction.
async fn record(
    scope: &Scope,
    vault: &Vault,
    title: &str,
    id: &str,
    uses: Vec<SecretAction<'_>>,
    call: &str,
    decision: Option<&Value>,
) -> Result<(), crate::store::StoreError> {
    scope
        .store
        .scoped(&scope.agent, async |transaction| {
            for action in uses {
                let row = SecretUse {
                    action,
                    title,
                    item: id,
                    vault: vault.name(),
                    by: SecretBy::Call {
                        conversation: scope.conversation,
                        call,
                    },
                };
                work::secret_use(transaction, row).await?;
            }
            let Some(data) = decision else {
                return Ok(());
            };
            if let Some(goal) = goal::of_conversation(transaction, scope.conversation).await? {
                let decision = Decision {
                    content: Content::Data(data),
                    origin: Origin::Agent,
                    tier: Some(2),
                    todo: None,
                    message: None,
                    why: None,
                };
                work::decision_add(transaction, goal.id, decision).await?;
                // In an app conversation the agent's reply tells the person; a goal's session has no reply to them.
                let notice = Notice::SecretWrite(data);
                work::notice_add(transaction, &scope.agent, notice, Some(goal.id.0)).await?;
            }
            Ok(())
        })
        .await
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
/// outside the folder is refused: this is what keeps the tool from reading or removing any other file. A file that
/// exists is outside a folder that does not.
fn read(path: &str, scratch: &Path) -> Result<(String, PathBuf), String> {
    let unreadable = |error| format!("could not read {path}: {error}");
    let file = fs::canonicalize(scratch.join(path)).map_err(unreadable)?;
    if !fs::canonicalize(scratch).is_ok_and(|folder| file.starts_with(folder)) {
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
    use std::fs;

    use super::{generate, read};

    #[test]
    fn a_file_that_exists_is_refused_as_outside_a_scratch_folder_that_does_not() {
        let folder =
            std::env::temp_dir().join(format!("lina-secrets-outside-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let kept = folder.join("key.txt");
        fs::write(&kept, "a-key\n").unwrap();
        let path = kept.to_str().unwrap();

        let refused = read(path, &folder.join("no-such-scratch")).unwrap_err();
        fs::remove_dir_all(&folder).unwrap();

        assert_eq!(
            refused,
            format!("{path} is not in this conversation's scratch folder ($TMPDIR)")
        );
    }

    #[test]
    fn a_generated_value_is_32_ascii_letters_and_digits() {
        let value = generate();

        assert_eq!(value.len(), 32);
        assert!(value.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    }
}
