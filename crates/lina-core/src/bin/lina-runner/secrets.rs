//! The vault items a run is handed (docs/design/secrets.md, "A run"): set on the tool's process, named in its brief,
//! masked in its log, and searched for in everything the run sends. A value is on disk only as the file of a `file`
//! entry, in tasks/<task id>/secrets/, beside work/ so no checkout, push or artifact holds it, and only while the
//! tool's process group lives.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{self, Path};

use lina_core::redact::Exact;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::folder::SECRETS;
use crate::protocol::Handed;

/// The most of a file or a git object in memory at once while it is searched.
const CHUNK: usize = 1024 * 1024;

/// The fewest characters a line of a value of several lines has to be masked on its own: the core hands no shorter
/// value, as shorter text cannot be told apart from ordinary text.
const LINE_MIN: usize = 8;

/// Removes the secrets folder of every task. A runner that starts holds no value yet, so a folder there is one that a
/// runner which stopped mid-run left.
pub fn clear(folder: &Path) -> io::Result<()> {
    let tasks = match fs::read_dir(folder.join("tasks")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        tasks => tasks?,
    };
    for task in tasks {
        remove(&task?.path().join(SECRETS))?;
    }
    Ok(())
}

/// Removes a run's secrets folder, which a run with no file entry never made.
pub fn remove(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        removed => removed,
    }
}

/// Sets each item's variable on the tool's command, on top of the runner's environment. A file entry's value is
/// written to `dir`/<env>, which only its owner may read, and the variable holds that file's absolute path, as the tool
/// starts in work/.
pub fn hand(dir: &Path, secrets: &[Handed], command: &mut Command) -> io::Result<()> {
    for handed in secrets {
        if !handed.file {
            command.env(&handed.env, OsStr::from_bytes(&handed.value));
            continue;
        }
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let path = path::absolute(dir.join(&handed.env))?;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?
            .write_all(&handed.value)?;
        command.env(&handed.env, path);
    }
    Ok(())
}

/// The brief's line for each item. It names the variable and the item's title, never the value, so the brief may be
/// stored and passed as an argument.
pub fn brief_note(secrets: &[Handed]) -> String {
    if secrets.is_empty() {
        return String::new();
    }
    let mut note = String::from("\n\n");
    for Handed {
        env, item, file, ..
    } in secrets
    {
        let line = if *file {
            format!(
                "{env} holds the path of a file that holds the item \"{item}\". Use it. Never print the file and never \
                 copy it.\n"
            )
        } else {
            format!(
                "{env} holds the item \"{item}\". Use it. Never print it and never write it to a file.\n"
            )
        };
        note.push_str(&line);
    }
    note
}

/// The mask of the run's log: each whole value, and each line of LINE_MIN characters or more of a value of several
/// lines, which a tool may print on its own, as `[secret <ENV>]`. Each is masked also as a JSON string holds it, as a
/// tool that writes a stream of events prints it.
pub fn mask(secrets: &[Handed]) -> Exact {
    let mut values = Vec::new();
    for handed in secrets {
        let label = format!("[secret {}]", handed.env).into_bytes();
        let mut printed = vec![handed.value.as_slice()];
        let lines: Vec<&[u8]> = handed.value.split(|&byte| byte == b'\n').collect();
        if lines.len() > 1 {
            let long = |line: &&[u8]| String::from_utf8_lossy(line).chars().count() >= LINE_MIN;
            printed.extend(lines.into_iter().filter(long));
        }
        for text in printed {
            if let Some(escaped) = escaped(text) {
                values.push((escaped, label.clone()));
            }
            values.push((text.to_vec(), label.clone()));
        }
    }
    Exact::labelled(values)
}

/// `value` as a JSON string holds it, where that differs. A value that is no text is in no JSON string.
fn escaped(value: &[u8]) -> Option<Vec<u8>> {
    let quoted = serde_json::to_string(std::str::from_utf8(value).ok()?).ok()?;
    let inner = &quoted.as_bytes()[1..quoted.len() - 1];
    (inner != value).then(|| inner.to_vec())
}

/// `line` as the log's mask leaves it: the tool's last line, which goes to the core. It is read from log.txt, where the
/// tool can write past the mask of its output.
pub fn masked(secrets: &[Handed], line: &str) -> String {
    let mut mask = mask(secrets);
    let mut bytes = mask.push(line.as_bytes());
    bytes.extend(mask.end());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Finds the first of the run's values in a stream fed a chunk at a time. It keeps the last bytes it was fed, one fewer
/// than the longest value has, so a value split between two chunks at any byte is found.
pub struct Search<'a> {
    secrets: &'a [Handed],
    keep: usize,
    tail: Vec<u8>,
}

impl<'a> Search<'a> {
    pub fn new(secrets: &'a [Handed]) -> Self {
        let longest = secrets
            .iter()
            .map(|handed| handed.value.len())
            .max()
            .unwrap_or(0);
        Self {
            secrets,
            keep: longest.saturating_sub(1),
            tail: Vec::new(),
        }
    }

    /// The first item, in the order handed, whose whole value the stream holds up to the end of `bytes`.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<&'a Handed> {
        self.tail.extend_from_slice(bytes);
        let found = self
            .secrets
            .iter()
            .find(|handed| holds(&self.tail, &handed.value));
        let read = self.tail.len().saturating_sub(self.keep);
        self.tail.drain(..read);
        found
    }
}

/// Whether `text` holds `value`. An empty value is in no text.
fn holds(text: &[u8], value: &[u8]) -> bool {
    !value.is_empty() && text.windows(value.len()).any(|window| window == value)
}

/// The first item whose value `reader` holds, read a chunk at a time, so a large file never sits in memory whole.
pub async fn search(
    mut reader: impl AsyncRead + Unpin,
    secrets: &[Handed],
) -> io::Result<Option<&Handed>> {
    let mut search = Search::new(secrets);
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        if let Some(found) = search.feed(&chunk[..read]) {
            return Ok(Some(found));
        }
    }
}

/// Copies the file at `path` to `copy`, which only its owner may read, and answers the first item whose value the
/// copied bytes hold. The copy is what is sent, so what was searched and what leaves the machine are the same bytes.
pub async fn snapshot<'a>(
    path: &Path,
    copy: &Path,
    secrets: &'a [Handed],
) -> io::Result<Option<&'a Handed>> {
    let mut from = tokio::fs::File::open(path).await?;
    let mut into = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(copy)
        .await?;
    let mut search = Search::new(secrets);
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = from.read(&mut chunk).await?;
        if read == 0 {
            into.flush().await?;
            return Ok(None);
        }
        if let Some(found) = search.feed(&chunk[..read]) {
            return Ok(Some(found));
        }
        into.write_all(&chunk[..read]).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handed(env: &str, value: &[u8]) -> Handed {
        Handed {
            item: "mail".to_owned(),
            env: env.to_owned(),
            file: false,
            value: value.to_vec(),
        }
    }

    #[test]
    fn a_value_split_at_any_byte_is_found_and_only_where_it_is() {
        let secrets = [
            handed("EMPTY", b""),
            handed("MAIL_PASSWORD", b"mail-pass-7f3k"),
        ];
        let stream = b"sent mail-pass-7f3k once";

        for split in 0..=stream.len() {
            let mut search = Search::new(&secrets);
            let found = search
                .feed(&stream[..split])
                .or_else(|| search.feed(&stream[split..]));
            assert_eq!(
                found.map(|handed| handed.env.as_str()),
                Some("MAIL_PASSWORD"),
                "split at {split}"
            );
        }
        let mut search = Search::new(&secrets);
        assert!(stream.iter().any(|byte| search.feed(&[*byte]).is_some()));
        let mut search = Search::new(&secrets);
        assert!(search.feed(b"sent mail-pass-7f3 once").is_none());
    }

    #[tokio::test]
    async fn a_copy_holds_the_bytes_that_were_searched_whatever_is_written_after() {
        let dir = std::env::temp_dir().join(format!("lina-runner-copy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (file, copy) = (dir.join("notes.md"), dir.join("upload"));
        let secrets = [handed("MAIL_PASSWORD", b"mail-pass-7f3k")];

        fs::write(&file, "signed in\n").unwrap();
        assert!(snapshot(&file, &copy, &secrets).await.unwrap().is_none());
        fs::write(&file, "signed in with mail-pass-7f3k\n").unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"signed in\n");
        let found = snapshot(&file, &copy, &secrets).await.unwrap();
        assert_eq!(
            found.map(|handed| handed.env.as_str()),
            Some("MAIL_PASSWORD")
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
