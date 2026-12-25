use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use super::frame::{Open, Outcome, Usage, When};
use super::pump::{self, Handle, Launch, Report};
use super::session::{End, Event};
use crate::permissions::redact;

pub const ROUND_LIMIT: std::num::NonZeroU32 = std::num::NonZeroU32::new(30).unwrap();

#[derive(Default)]
pub struct Access {
    pub expected_build: Option<String>,
    pub ports: Vec<u16>,
    pub readable: Vec<PathBuf>,
}

pub enum Start<'a> {
    First(&'a str),
    Resume,
}

pub struct Worker {
    pending_notes: std::collections::BTreeSet<Uuid>,
    pub handle: Handle,
    reports: UnboundedReceiver<Report>,
    pub journal: Journal,
}

/// Where the task folder `task` really is. What holds it belongs to the node and may be a link the operator made. The
/// folder itself and all below it can be changed by a run, so a link there is not followed: a path built on this one is
/// no canonical path then, and is refused as a folder to write.
pub fn placed(task: &Path) -> io::Result<PathBuf> {
    let (Some(tasks), Some(name)) = (task.parent(), task.file_name()) else {
        return Err(io::Error::other(format!(
            "{} is no task folder",
            task.display()
        )));
    };
    Ok(fs::canonicalize(tasks)?.join(name))
}

/// The folders of one task.
#[derive(Clone, Copy)]
pub struct Folders<'a> {
    /// The task folder, which its runs may change.
    pub task: &'a Path,
    /// Holds the journals of its runs. No run may be given this folder.
    pub journals: &'a Path,
}

impl Worker {
    /// Keeps the journal in `root` itself.
    pub fn start(program: &Path, root: &Path, open: Open, start: Start<'_>) -> io::Result<Self> {
        let folders = Folders {
            task: root,
            journals: root,
        };
        Self::start_with_outbound(
            program,
            folders,
            open,
            start,
            Vec::new(),
            None,
            Access::default(),
        )
    }

    pub fn start_with_outbound(
        program: &Path,
        folders: Folders<'_>,
        open: Open,
        start: Start<'_>,
        variables: Vec<(&'static str, String)>,
        tmp: Option<&Path>,
        access: Access,
    ) -> io::Result<Self> {
        let run = Uuid::parse_str(&open.session).map_err(|_| invalid())?;
        let root = &placed(folders.task)?;
        let dir = root.join(run.to_string());
        if matches!(start, Start::First(_)) {
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            fs::create_dir(dir.join("home"))?;
            if tmp.is_none() {
                fs::create_dir(dir.join("tmp"))?;
            }
        }
        let tmp_dir = tmp.map_or_else(|| dir.join("tmp"), Path::to_path_buf);
        let mut launch =
            Launch::worker(program.into(), root.join("work"), dir.join("home"), tmp_dir);
        launch.expected_build = access.expected_build;
        launch.variables = variables;
        launch.outbound_ports = access.ports;
        launch.readable = access.readable;
        Self::start_launch(folders.journals, run, open, start, launch)
    }

    pub fn start_contained(
        runtime: &Path,
        runtime_args: Vec<OsString>,
        build: String,
        folders: Folders<'_>,
        open: Open,
        start: Start<'_>,
    ) -> io::Result<Self> {
        let run = Uuid::parse_str(&open.session).map_err(|_| invalid())?;
        let root = folders.task;
        let dir = root.join(run.to_string());
        if matches!(start, Start::First(_)) {
            if !dir.exists() {
                fs::DirBuilder::new().mode(0o700).create(&dir)?;
            }
            let home = dir.join("home");
            if !home.exists() {
                fs::create_dir(&home)?;
            }
        }
        let mut launch = Launch::contained(
            runtime.to_path_buf(),
            runtime_args,
            root.join("work"),
            dir.join("home"),
        );
        launch.expected_build = Some(build);
        Self::start_launch(folders.journals, run, open, start, launch)
    }

    fn start_launch(
        journals: &Path,
        run: Uuid,
        mut open: Open,
        start: Start<'_>,
        launch: Launch,
    ) -> io::Result<Self> {
        let hidden = open
            .env
            .0
            .values()
            .chain(open.models.iter().filter_map(|m| m.api_key.as_ref()))
            .filter(|s| !s.is_empty())
            .cloned()
            .collect();
        let mut journal = Journal::open(journals, run, matches!(start, Start::First(_)), hidden)?;
        journal.request_ids = open.request_ids;
        let lines = match start {
            Start::First(_) => Vec::new(),
            Start::Resume => journal.replay()?,
        };
        open.round_limit = Some(open.round_limit.map_or(ROUND_LIMIT, |n| n.min(ROUND_LIMIT)));
        let (handle, reports) = pump::start(open, lines, launch)?;
        match start {
            Start::First(brief) => handle.say(brief, When::Now, None),
            Start::Resume => handle.retry(),
        }
        Ok(Self {
            pending_notes: Default::default(),
            handle,
            reports,
            journal,
        })
    }

    pub fn note(&mut self, id: Uuid, text: String) -> io::Result<()> {
        if !self.pending_notes.insert(id) || !self.handle.note(id, text) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    pub async fn next(&mut self) -> io::Result<Report> {
        loop {
            let report = self
                .reports
                .recv()
                .await
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
            if let Report::Event(event) = &report {
                match event {
                    Event::Noted { note_id, .. } if !self.pending_notes.remove(note_id) => {
                        return Err(invalid());
                    }
                    // The previous turn can settle while a note is still on its way to the engine.
                    Event::Settled {
                        outcome: Outcome::Completed,
                        ..
                    } if !self.pending_notes.is_empty() => continue,
                    _ => {}
                }
                if let Err(error) = self.journal.keep(event) {
                    self.handle.ender().end(End::Store);
                    while self.reports.recv().await.is_some() {}
                    return Err(error);
                }
                if matches!(event, Event::Settled { .. }) {
                    self.handle.ender().end(End::Closed);
                }
            }
            return Ok(report);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub request_id: Uuid,
    #[serde(flatten)]
    pub usage: Usage,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Change {
    Usage(Box<Request>),
    Recorded(Uuid),
    Line(String),
    Rewrite {
        from: usize,
        lines: Vec<String>,
        size: u64,
    },
    Completed,
}

pub struct Journal {
    file: File,
    state: Records,
    /// The engine was opened with `request_ids`.
    request_ids: bool,
}

struct Records {
    hidden: Vec<String>,
    offsets: Vec<u64>,
    pending: VecDeque<Request>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "cannot resume this run")
}

fn truncate_partial_record(file: &File) -> io::Result<()> {
    let len = file.metadata()?.len();
    let mut end = len;
    let mut buf = [0; 4096];
    while end > 0 {
        let start = end.saturating_sub(buf.len() as u64);
        let block = &mut buf[..(end - start) as usize];
        file.read_exact_at(block, start)?;
        if let Some(last) = block.iter().rposition(|&byte| byte == b'\n') {
            end = start + last as u64 + 1;
            break;
        }
        end = start;
    }
    if end != len {
        file.set_len(end)?;
        file.sync_data()?;
    }
    Ok(())
}

impl Journal {
    pub fn pending(&self) -> Option<&Request> {
        self.state.pending.front()
    }

    pub fn recorded(&mut self, request_id: Uuid) -> io::Result<()> {
        self.write(Change::Recorded(request_id))
    }

    /// The name of the run's journal in the folder that holds it.
    pub fn name(run: Uuid) -> String {
        format!("{run}.jsonl")
    }

    pub fn recover_usage(journals: &Path, run: Uuid) -> io::Result<Self> {
        let mut journal = Self::open(journals, run, false, Vec::new())?;
        for row in BufReader::new(journal.file.try_clone()?).lines() {
            let change = serde_json::from_str(&row?).map_err(|_| invalid())?;
            if matches!(change, Change::Usage(_) | Change::Recorded(_)) {
                journal.state.apply(&change)?;
            }
        }
        Ok(journal)
    }

    fn open(journals: &Path, run: Uuid, create: bool, hidden: Vec<String>) -> io::Result<Self> {
        let path = journals.join(Self::name(run));
        let mut options = OpenOptions::new();
        options
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        let file = options.create_new(create).open(path)?;
        file.try_lock()?;
        let journal = Self {
            file,
            state: Records::new(hidden),
            request_ids: false,
        };
        if !create {
            truncate_partial_record(&journal.file)?;
        }
        Ok(journal)
    }

    fn replay(&mut self) -> io::Result<Vec<String>> {
        self.state
            .replay(BufReader::new(self.file.try_clone()?), false)
    }

    pub fn completed_lines(journals: &Path, run: Uuid) -> io::Result<Vec<String>> {
        let path = journals.join(Self::name(run));
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        Records::new(Vec::new()).replay(BufReader::new(file), true)
    }

    pub fn validate_snapshot(text: &str) -> io::Result<Vec<Uuid>> {
        if !text.ends_with('\n') {
            return Err(invalid());
        }
        let mut state = Records::new(Vec::new());
        state.replay(text.as_bytes(), false)?;
        Ok(state.pending.into_iter().map(|r| r.request_id).collect())
    }
}

impl Records {
    fn new(hidden: Vec<String>) -> Self {
        Self {
            hidden,
            offsets: vec![0],
            pending: VecDeque::new(),
        }
    }
    fn replay(&mut self, reader: impl BufRead, completed: bool) -> io::Result<Vec<String>> {
        let mut lines = Vec::new();
        let mut settled = false;
        for row in reader.lines() {
            let change = serde_json::from_str(&row?).map_err(|_| invalid())?;
            self.apply(&change)?;
            match change {
                Change::Line(line) => lines.push(line),
                Change::Rewrite {
                    from, lines: rest, ..
                } => {
                    lines.truncate(from);
                    lines.extend(rest);
                }
                Change::Completed => settled = true,
                Change::Usage(_) | Change::Recorded(_) => {}
            }
        }
        if lines.is_empty() || settled != completed {
            return Err(invalid());
        }
        Ok(lines)
    }
}
impl Journal {
    fn keep(&mut self, event: &Event) -> io::Result<()> {
        let change = match event {
            // An engine stopped before the first event of an answer reports that request without its id. The core holds
            // the request under the id it was sent with and writes its row itself; a new id would add a second one.
            Event::Usage(usage)
                if self.request_ids
                    && usage.request.is_none()
                    && !usage.measured
                    && usage.cost.is_none()
                    && !usage.failed =>
            {
                return Ok(());
            }
            Event::Usage(usage) => Change::Usage(Box::new(Request {
                request_id: usage
                    .request
                    .as_deref()
                    .copied()
                    .unwrap_or_else(Uuid::new_v4),
                usage: Usage {
                    request: None,
                    ..usage.clone()
                },
            })),
            Event::Line(line) => Change::Line(line.clone()),
            Event::Rewrite { from, lines, size } => Change::Rewrite {
                from: usize::try_from(*from).map_err(|_| invalid())?,
                lines: lines.clone(),
                size: *size,
            },
            Event::Settled {
                outcome: Outcome::Completed | Outcome::RoundLimit,
                ..
            } => Change::Completed,
            _ => return Ok(()),
        };
        self.write(change)
    }

    fn write(&mut self, change: Change) -> io::Result<()> {
        self.state.apply(&change)?;
        let mut bytes = serde_json::to_vec(&change)?;
        bytes.push(b'\n');
        self.file.write_all(&bytes)?;
        self.file.sync_data()
    }
}
impl Records {
    fn apply(&mut self, change: &Change) -> io::Result<()> {
        let (lines, expected) = match change {
            Change::Usage(request) => {
                if !self.safe(&serde_json::to_value(&request.usage)?) {
                    return Err(invalid());
                }
                self.pending.push_back(Request::clone(request));
                return Ok(());
            }
            Change::Recorded(id) => {
                if self.pending.front().map(|request| &request.request_id) != Some(id) {
                    return Err(invalid());
                }
                self.pending.pop_front();
                return Ok(());
            }
            Change::Line(line) => (std::slice::from_ref(line), None),
            Change::Rewrite { from, lines, size } if *from < self.offsets.len() => {
                self.offsets.truncate(from + 1);
                (lines.as_slice(), Some(*size))
            }
            Change::Rewrite { .. } => return Err(invalid()),
            Change::Completed => return Ok(()),
        };
        for line in lines {
            let value = serde_json::from_str::<Value>(line).map_err(|_| invalid())?;
            if !value.is_object() || !self.safe(&value) {
                return Err(invalid());
            }
            self.offsets
                .push(self.offsets.last().unwrap() + line.len() as u64 + 1);
        }
        if expected.is_some_and(|size| self.offsets.last() != Some(&size)) {
            return Err(invalid());
        }
        Ok(())
    }

    fn safe(&self, value: &Value) -> bool {
        let safe = |s: &str| {
            !self.hidden.iter().any(|secret| s.contains(secret)) && redact::stored(s) == s
        };
        match value {
            Value::String(s) => safe(s),
            Value::Array(values) => values.iter().all(|v| self.safe(v)),
            Value::Object(map) => map.iter().all(|(k, v)| safe(k) && self.safe(v)),
            _ => true,
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // Unlock explicitly rather than relying on close(fd): a concurrent process spawn on another
        // thread duplicates the fd across fork until exec, keeping the flock held after drop.
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_usage_frame_is_kept_under_the_id_its_request_was_sent_with_and_under_a_new_one_without_it()
    {
        let root = std::env::temp_dir().join(format!("lina-journal-id-{}", Uuid::new_v4()));
        let run = Uuid::new_v4();
        fs::create_dir_all(&root).unwrap();
        let mut journal = Journal::open(&root, run, true, Vec::new()).unwrap();
        let sent = Uuid::new_v4();
        let frame = |request: Option<Uuid>| {
            let mut line = serde_json::json!({"type": "usage", "model": "m", "input": 0, "output": 0,
                "cache_read": 0, "cache_write": 0, "started_at": 1, "duration_ms": 1, "failed": false});
            if let Some(id) = request {
                line["request"] = serde_json::json!(id);
            }
            match super::super::frame::decode(line.to_string().as_bytes()) {
                Ok(super::super::frame::FromEngine::Usage(usage)) => Event::Usage(usage),
                _ => panic!("a usage frame: {line}"),
            }
        };
        journal.keep(&frame(Some(sent))).unwrap();
        journal.keep(&frame(None)).unwrap();
        drop(journal);
        let mut kept = Journal::recover_usage(&root, run).unwrap();
        let first = kept.pending().unwrap().clone();
        assert_eq!(first.request_id, sent);
        let body = serde_json::to_value(&first).unwrap();
        assert!(body.get("request").is_none(), "{body}");
        kept.recorded(sent).unwrap();
        let second = kept.pending().unwrap().request_id;
        assert!(second != sent && !second.is_nil());
        drop(kept);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_an_empty_usage_frame_without_the_id_its_engine_should_name_is_left_out() {
        let empty = serde_json::json!({"type": "usage", "model": "m", "input": 0, "output": 0,
            "cache_read": 0, "cache_write": 0, "started_at": 1, "duration_ms": 0, "failed": false});
        for (request_ids, more, kept) in [
            (true, serde_json::json!({}), false),
            (false, serde_json::json!({}), true),
            (true, serde_json::json!({"request": Uuid::new_v4()}), true),
            (
                true,
                serde_json::json!({"measured": true, "provided": ["input"], "input": 5}),
                true,
            ),
            (true, serde_json::json!({"cost": 0.25}), true),
            (
                true,
                serde_json::json!({"failed": true, "failure": "quota"}),
                true,
            ),
        ] {
            let root = std::env::temp_dir().join(format!("lina-journal-empty-{}", Uuid::new_v4()));
            let run = Uuid::new_v4();
            fs::create_dir_all(&root).unwrap();
            let mut journal = Journal::open(&root, run, true, Vec::new()).unwrap();
            journal.request_ids = request_ids;
            let mut line = empty.clone();
            line.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            let usage = match super::super::frame::decode(line.to_string().as_bytes()) {
                Ok(super::super::frame::FromEngine::Usage(usage)) => usage,
                _ => panic!("a usage frame: {line}"),
            };
            journal.keep(&Event::Usage(usage)).unwrap();
            drop(journal);
            let read = Journal::recover_usage(&root, run).unwrap();
            assert_eq!(
                read.pending().is_some(),
                kept,
                "request_ids={request_ids} {line}"
            );
            drop(read);
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn dropping_a_journal_releases_its_lock_even_with_a_cloned_fd() {
        let root = std::env::temp_dir().join(format!("lina-journal-lock-{}", Uuid::new_v4()));
        let run = Uuid::new_v4();
        fs::create_dir_all(&root).unwrap();

        let journal = Journal::open(&root, run, true, Vec::new()).unwrap();
        let inherited = journal.file.try_clone().unwrap();
        drop(journal);

        let reopened = Journal::recover_usage(&root, run);
        let error = reopened.err();
        drop(inherited);
        let _ = fs::remove_dir_all(&root);
        assert!(
            error.is_none(),
            "reopen failed while duplicated fd was still open: {error:?}"
        );
    }
}
