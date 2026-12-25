//! Per-run vault secrets: handoff in variables, removal of the files older nodes left, log masking (including
//! JSON-escaped values), and chunked leak scanning.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use lina_core::permissions::redact::Exact;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::folder::{Dir, SECRETS};
use crate::protocol::Handed;

const CHUNK: usize = 1024 * 1024;
/// Minimum line length for individual lines of a multi-line secret to be masked on their own.
const LINE_MIN: usize = 8;

/// Clears what older nodes left in the tasks' secrets folders. A run can write its task's folder, so no link is followed
/// there, and a folder that cannot be cleared is named in the node's output and tried again at the next start.
pub fn clear(folder: &Path) -> io::Result<()> {
    let tasks = match Dir::open(&folder.join("tasks"), "") {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        tasks => tasks?,
    };
    for name in tasks.names()? {
        let cleared = tasks
            .folder(&name)
            .and_then(|task| task.map_or(Ok(()), |task| task.remove(SECRETS)));
        if let Err(error) = cleared {
            eprintln!(
                "lina-node: could not make sure that no secrets folder is left in task {name:?}: {error}"
            );
        }
    }
    Ok(())
}

/// Hands each value in its variable. No value is written to a file: [`crate::drive`] ends a run that asks for one
/// before its tool starts.
pub fn hand(secrets: &[Handed], command: &mut Command) {
    for handed in secrets {
        command.env(&handed.env, OsStr::from_bytes(&handed.value));
    }
}

pub fn brief_note(secrets: &[Handed]) -> String {
    if secrets.is_empty() {
        return String::new();
    }
    let mut note = String::from("\n\n");
    for Handed { env, item, .. } in secrets {
        note.push_str(&format!(
            "{env} holds the item \"{item}\". Use it. Never print it and never write it to a file.\n"
        ));
    }
    note
}

fn json_escaped(text: &[u8]) -> Option<Vec<u8>> {
    let value = serde_json::to_string(std::str::from_utf8(text).ok()?).ok()?;
    let inner = &value.as_bytes()[1..value.len() - 1];
    (inner != text).then(|| inner.to_vec())
}

pub fn spellings(value: &[u8]) -> Vec<Vec<u8>> {
    let mut values = Vec::new();
    let mut printed = vec![value];
    let lines: Vec<&[u8]> = value.split(|&b| b == b'\n').collect();
    if lines.len() > 1 {
        printed.extend(
            lines
                .into_iter()
                .filter(|l| String::from_utf8_lossy(l).chars().count() >= LINE_MIN),
        );
    }
    for text in printed {
        if let Some(esc) = json_escaped(text) {
            values.push(esc);
        }
        values.push(text.to_vec());
    }
    values
}

pub fn mask(secrets: &[Handed]) -> Exact {
    Exact::labelled(secrets.iter().flat_map(|handed| {
        let label = format!("[secret {}]", handed.env).into_bytes();
        spellings(&handed.value)
            .into_iter()
            .map(move |value| (value, label.clone()))
    }))
}

pub fn masked(secrets: &[Handed], line: &str) -> String {
    let mut m = mask(secrets);
    let mut bytes = m.push(line.as_bytes());
    bytes.extend(m.end());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Masks every string in `value`, at any depth, as [`masked`] masks a line.
pub fn masked_value(secrets: &[Handed], value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => Value::String(masked(secrets, &text)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| masked_value(secrets, item))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, item)| (key, masked_value(secrets, item)))
                .collect(),
        ),
        other => other,
    }
}

pub struct Search<'a> {
    secrets: &'a [Handed],
    keep: usize,
    tail: Vec<u8>,
}

impl<'a> Search<'a> {
    pub fn new(secrets: &'a [Handed]) -> Self {
        Self {
            secrets,
            keep: secrets
                .iter()
                .map(|h| h.value.len())
                .max()
                .unwrap_or(0)
                .saturating_sub(1),
            tail: Vec::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Option<&'a Handed> {
        self.tail.extend_from_slice(bytes);
        let found = self.secrets.iter().find(|h| {
            !h.value.is_empty() && self.tail.windows(h.value.len()).any(|w| w == h.value)
        });
        let read = self.tail.len().saturating_sub(self.keep);
        self.tail.drain(..read);
        found
    }
}

async fn scan_stream<'a>(
    mut reader: impl AsyncRead + Unpin,
    mut into: Option<&mut File>,
    secrets: &'a [Handed],
) -> io::Result<Option<&'a Handed>> {
    let (mut search, mut chunk) = (Search::new(secrets), vec![0; CHUNK]);
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            if let Some(file) = into.as_deref_mut() {
                file.flush().await?;
            }
            return Ok(None);
        }
        if let Some(found) = search.feed(&chunk[..read]) {
            return Ok(Some(found));
        }
        if let Some(file) = into.as_deref_mut() {
            file.write_all(&chunk[..read]).await?;
        }
    }
}

pub async fn search(
    reader: impl AsyncRead + Unpin,
    secrets: &[Handed],
) -> io::Result<Option<&Handed>> {
    scan_stream(reader, None, secrets).await
}

/// Copies `from` into `folder` while scanning and gives the copy, or the secret found. Give it a folder no run is given
/// to write, so that scanned and uploaded bytes are identical.
pub async fn snapshot<'a>(
    from: File,
    folder: &Path,
    secrets: &'a [Handed],
) -> io::Result<Result<File, &'a Handed>> {
    let mut copy = File::from_std(Dir::open(folder, "")?.unnamed("upload")?);
    let found = scan_stream(from, Some(&mut copy), secrets).await?;
    Ok(found.map_or(Ok(copy), Err))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::protocol::from_start;
    use crate::test_support::{TempDir, handed, write};

    #[test]
    fn a_value_in_a_calls_arguments_is_masked_at_any_depth_and_nothing_else_changes() {
        let secrets = [handed("MAIL_PASSWORD", b"mail-pass-7f3k")];
        let args = serde_json::json!({"call": "begin", "kind": "message", "ok": true, "content": {
            "to": "ops@example.com", "lines": ["sign in with mail-pass-7f3k", 3]
        }});
        assert_eq!(masked_value(&secrets, args), serde_json::json!({"call": "begin", "kind": "message", "ok": true,
            "content": {"to": "ops@example.com", "lines": ["sign in with [secret MAIL_PASSWORD]", 3]}}));
    }

    #[test]
    fn a_value_split_at_any_byte_is_found_and_only_where_it_is() {
        let secrets = [handed("EMPTY", b""), handed("MAIL_PASSWORD", b"mail-pass-7f3k")];
        let stream = b"sent mail-pass-7f3k once";
        for split in 0..=stream.len() {
            let mut s = Search::new(&secrets);
            let found = s.feed(&stream[..split]).or_else(|| s.feed(&stream[split..]));
            assert_eq!(found.map(|h| h.env.as_str()), Some("MAIL_PASSWORD"), "split at {split}");
        }
        let mut s = Search::new(&secrets);
        assert!(stream.iter().any(|b| s.feed(&[*b]).is_some()));
        assert!(Search::new(&secrets).feed(b"sent mail-pass-7f3 once").is_none());
    }

    #[test]
    fn a_secrets_folder_that_cannot_be_removed_keeps_neither_the_node_nor_the_other_tasks_from_being_cleared() {
        let temp = TempDir::new("secrets-shut");
        let secrets = |task: &str| temp.path().join("tasks").join(task).join(SECRETS);
        for task in ["1", "2", "3", "4"] { write(&secrets(task).join("KEY"), "value"); }
        let shut = secrets("2");
        let rights = |mode| fs::set_permissions(&shut, fs::Permissions::from_mode(mode)).unwrap();
        rights(0o500);
        let cleared = clear(temp.path());
        rights(0o700);
        assert!(cleared.is_ok(), "one task's folder keeps the node from starting: {cleared:?}");
        assert!(shut.join("KEY").exists(), "set-up: the folder could be removed");
        for task in ["1", "3", "4"] { assert!(!secrets(task).exists(), "the secrets of task {task} are left"); }
    }

    #[test]
    fn a_link_in_place_of_a_task_folder_costs_no_secrets_folder_where_it_leads() {
        let temp = TempDir::new("secrets-link");
        let (own, other) = (temp.path().join("tasks/own"), temp.path().join("other"));
        for dir in [&own, &other] { write(&dir.join(SECRETS).join("KEY"), "value"); }
        symlink(&other, temp.path().join("tasks/linked")).unwrap();
        let link = temp.path().join("tasks/inner").join(SECRETS);
        fs::create_dir(link.parent().unwrap()).unwrap();
        symlink(other.join(SECRETS), &link).unwrap();
        clear(temp.path()).unwrap();
        assert!(!link.is_symlink(), "a link in the place of a secrets folder is left");
        assert!(!own.join(SECRETS).exists(), "set-up: nothing was cleared");
        assert!(other.join(SECRETS).join("KEY").exists(), "the node removed a folder where the link leads");
    }

    #[tokio::test]
    async fn a_copy_holds_the_bytes_that_were_searched_whatever_is_written_after() {
        let temp = TempDir::new("secrets-copy");
        let file = temp.path().join("notes.md");
        let secrets = [handed("MAIL_PASSWORD", b"mail-pass-7f3k")];
        fs::write(&file, "signed in\n").unwrap();
        let open = || File::from_std(fs::File::open(&file).unwrap());
        let copy = snapshot(open(), temp.path(), &secrets).await.unwrap().ok().unwrap();
        fs::write(&file, "signed in with mail-pass-7f3k\n").unwrap();
        let mut held = String::new();
        from_start(&copy).await.unwrap().read_to_string(&mut held).await.unwrap();
        assert_eq!(held, "signed in\n");
        let found = snapshot(open(), temp.path(), &secrets).await.unwrap().err();
        assert_eq!(found.map(|h| h.env.as_str()), Some("MAIL_PASSWORD"));
    }
}
