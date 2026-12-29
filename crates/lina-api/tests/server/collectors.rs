// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Collector plugins that run as programs, from the stored cursor to the search.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use lina_api::backend::*;
use lina_api::{Collected, Collector, Collectors, Config};
use lina_channels::sdk::*;

use crate::common::*;

const HEADER: &str = r#"{"type":"batch","version":1,"source":"example/owner"}"#;
/// Notes the request, then answers with the file named after its cursor. Without one
/// there is nothing new.
const PLUGIN: &str = r#"read -r request
printf '%s\n' "$request" >> "$1/requests"
cursor=${request#*\"cursor\":}; cursor=${cursor%%,*}; cursor=${cursor#\"}; cursor=${cursor%\"}
if [ -e "$1/$cursor" ]; then . "$1/$cursor"; else
  echo '{"type":"batch","version":1,"source":"example/owner"}'
  echo "{\"type\":\"status\",\"status\":\"ok\",\"cursor\":\"$cursor\"}"
fi
"#;

/// A plugin program in a folder of its own.
struct Plugin(PathBuf);

impl Plugin {
    fn new() -> Self {
        let name = format!("lina-collector-{}", Uuid::random().unwrap().simple());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("plugin.sh"), PLUGIN).unwrap();
        Self(folder)
    }

    /// What it answers to a request with this cursor, as shell commands.
    fn runs(&self, cursor: &str, script: &str) {
        fs::write(self.0.join("next"), script).unwrap();
        fs::rename(self.0.join("next"), self.0.join(cursor)).unwrap();
    }

    fn answers(&self, cursor: &str, lines: &[&str]) {
        let lines = [&[HEADER], lines].concat().join("\n");
        self.runs(cursor, &format!("cat <<'END'\n{lines}\nEND\n"));
    }

    fn requests(&self) -> Vec<String> {
        let requests = fs::read_to_string(self.0.join("requests")).unwrap_or_default();
        requests.lines().map(str::to_owned).collect()
    }

    fn collector(&self) -> Collector {
        Collector {
            source: source(),
            command: PluginCommand {
                program: "/bin/sh".into(),
                args: vec![self.0.join("plugin.sh").into(), self.0.clone().into()],
                pass_env: vec!["PATH".into()],
                timeout: Duration::from_secs(60),
            },
            every: Duration::from_millis(20),
            limit: Duration::from_secs(300),
        }
    }

    fn collect(&self, channels: &MemoryChannels) -> Collected {
        let channels: Channels = Box::new(channels.clone());
        self.collector()
            .collect_once(&Mutex::new(channels))
            .unwrap()
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn source() -> SourceId {
    SourceId::new("example/owner").unwrap()
}

fn family() -> Exclusion {
    Exclusion::Room(RoomKey::new(source(), RoomId::new("family").unwrap()))
}

fn message(room: &str, id: i64, edited: &str, body: &str) -> String {
    format!(
        r#"{{"type":"message","room":"{room}","native_id":"{id}","author":{{"id":"mina"}},"timestamp_us":170000000000000{id},"edited_us":{edited},"body":"{body}"}}"#
    )
}

fn host(channels: &MemoryChannels, script: &Script) -> Host {
    let store = MemoryStore::default();
    let host = Host::with_channels(store, channels, script, Config::default());
    eventually(|| host.get("/health/ready").status == 200);
    host
}

impl Host {
    fn bodies(&self, words: &str) -> Vec<String> {
        let path = format!("/api/lina/channels/messages?text={words}");
        let answer = self.get(&path).body;
        let messages = answer.get("messages").unwrap().list().iter();
        messages
            .map(|message| message.text_at(&["text"]).unwrap().to_owned())
            .collect()
    }

    fn incomplete(&self) -> Option<String> {
        let answer = self.get("/api/lina/channels/rooms").body;
        let sources = answer.get("incomplete").unwrap().list();
        let first = sources.first()?;
        first.text_at(&["code"]).map(str::to_owned)
    }

    fn push(&self, path: &str, body: &str) {
        let answer = self.raw(&format!(
            "POST /api/lina/channels/{path} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }
}

#[test]
fn a_cut_batch_goes_on_and_what_it_brings_is_found_edited_unsent_and_excluded_at_once() {
    let (plugin, channels, script) = (Plugin::new(), MemoryChannels::default(), Script::default());
    let host = host(&channels, &script);
    plugin.answers(
        "null",
        &[
            &message("family", 1, "null", "dinner at six"),
            &message("family", 2, "null", "dinner secret"),
            r#"{"type":"status","status":"ok","cursor":"a","has_more":true}"#,
        ],
    );
    // An edit, an unsent message and a copy. This batch does not say whether there is more.
    plugin.answers(
        "a",
        &[
            &message("family", 1, "1700000000000010", "dinner at seven"),
            &message("family", 2, "1700000000000011", ""),
            &message("family", 1, "null", "dinner at six"),
            &message("team", 3, "null", "team dinner"),
            r#"{"type":"status","status":"ok","cursor":"b"}"#,
        ],
    );
    let pass = plugin.collect(&channels);
    assert_eq!((pass.batches, pass.more), (3, false));
    assert_eq!(pass.status, PassStatus::Complete);
    let report = pass.report;
    assert_eq!((report.stored, report.revised, report.duplicate), (3, 2, 1));
    assert_eq!(channels.cursor(&source()).unwrap().as_deref(), Some("b"));

    assert_eq!(host.bodies("dinner"), ["team dinner", "dinner at seven"]);
    assert!(host.bodies("secret").is_empty());
    assert_eq!(host.bodies("").len(), 3, "no second copy of a message");
    host.say("who wrote about seven");
    script.with(|state| {
        let found = state.asks.last().unwrap().found.clone().unwrap().unwrap();
        assert_eq!(found.messages[0].body, "dinner at seven");
    });

    host.push("exclude", r#"{"source":"example/owner","room":"family"}"#);
    assert_eq!(host.bodies("dinner"), ["team dinner"]);
    // The plugin ignores what it was told about the room.
    plugin.answers(
        "b",
        &[
            &message("family", 4, "null", "late dinner"),
            r#"{"type":"status","status":"ok","cursor":"c","has_more":false}"#,
        ],
    );
    let pass = plugin.collect(&channels);
    assert_eq!((pass.batches, pass.report.excluded), (1, 1));
    let last = plugin.requests().pop().unwrap();
    assert!(
        last.contains(r#""cursor":"b","excluded_rooms":["family"]"#),
        "{last}"
    );
    assert_eq!(host.bodies("dinner"), ["team dinner"]);
    host.push("allow", r#"{"source":"example/owner","room":"family"}"#);
    assert!(host.bodies("late").is_empty(), "it was never stored");
}

/// A store that loses its connection for the next `faults` batches.
struct Failing {
    store: MemoryChannels,
    faults: usize,
}

impl ChannelStore for Failing {
    type Error = Fault;

    fn exclusions(&self) -> Result<ChannelExclusionPolicy, Fault> {
        self.store.exclusions()
    }
    fn exclude(&mut self, exclusion: Exclusion) -> Result<bool, Fault> {
        self.store.exclude(exclusion)
    }
    fn include(&mut self, exclusion: &Exclusion) -> Result<bool, Fault> {
        self.store.include(exclusion)
    }
    fn ingest(&mut self, all: Vec<ChannelMessage>, at: SystemTime) -> Result<IngestReport, Fault> {
        self.store.ingest(all, at)
    }
    fn cursor(&self, source: &SourceId) -> Result<Option<String>, Fault> {
        self.store.cursor(source)
    }
    fn store_batch(&mut self, batch: PluginBatch, at: SystemTime) -> Result<IngestReport, Fault> {
        if self.faults > 0 {
            self.faults -= 1;
            return Err(fault(FaultKind::Transient));
        }
        self.store.store_batch(batch, at)
    }
    fn incomplete(&self) -> Result<Vec<(SourceId, PassCode)>, Fault> {
        self.store.incomplete()
    }
    fn list_rooms(&self) -> Result<Vec<RoomSummary>, Fault> {
        self.store.list_rooms()
    }
    fn search(&self, query: &SearchQuery) -> Result<Page, Fault> {
        self.store.search(query)
    }
    fn room_context(
        &self,
        uid: &MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<RoomContext>, Fault> {
        self.store.room_context(uid, before, after)
    }
}

#[test]
fn a_batch_that_was_not_stored_is_asked_for_again() {
    let (plugin, memory) = (Plugin::new(), MemoryChannels::default());
    plugin.answers(
        "null",
        &[
            &message("team", 1, "null", "plan"),
            r#"{"type":"status","status":"ok","cursor":"a"}"#,
        ],
    );
    let channels: Channels = Box::new(Failing {
        store: memory.clone(),
        faults: 1,
    });
    let channels = Mutex::new(channels);
    let collector = plugin.collector();
    let failed = collector.collect_once(&channels).unwrap_err();
    assert_eq!(failed.kind, FaultKind::Transient);
    assert_eq!(memory.cursor(&source()).unwrap(), None);
    let pass = collector.collect_once(&channels).unwrap();
    assert_eq!(pass.report.stored, 1);
    let cursors = plugin.requests();
    assert!(cursors[1].contains(r#""cursor":null"#), "{cursors:?}");

    // The host reports a store that fails, which the store itself cannot.
    let failing = Failing {
        store: memory,
        faults: usize::MAX,
    };
    let running = Collectors::start(Box::new(failing), vec![collector]).unwrap();
    eventually(|| running.passes()[0].latest_failed().is_some());
    let passes = running.passes();
    assert_eq!(passes[0].latest_failed().unwrap().code, "transient");
    assert_eq!(passes[0].latest_good(), None);
}

#[test]
fn a_refused_permission_shows_until_a_later_pass_works_and_moves_no_cursor() {
    let (plugin, channels) = (Plugin::new(), MemoryChannels::default());
    let host = host(&channels, &Script::default());
    // Even a plugin that gives a cursor with its refusal.
    let refused = r#"{"type":"status","status":"failed","code":"grant_refused","cursor":"z"}"#;
    plugin.answers("null", &[refused]);
    let store = Box::new(channels.clone());
    let running = Collectors::start(store, vec![plugin.collector()]).unwrap();
    eventually(|| host.incomplete().as_deref() == Some("grant_refused"));
    eventually(|| running.passes()[0].latest_failed().is_some());
    let code = running.passes()[0].latest_failed().unwrap().code.clone();
    assert_eq!(code, "grant_refused");
    assert_eq!(channels.cursor(&source()).unwrap(), None);

    plugin.answers(
        "null",
        &[
            &message("team", 1, "null", "plan"),
            r#"{"type":"status","status":"ok","cursor":"a"}"#,
        ],
    );
    eventually(|| host.bodies("plan") == ["plan"]);
    eventually(|| host.incomplete().is_none());
    eventually(|| running.passes()[0].latest_good().is_some());

    let same = || vec![plugin.collector(), plugin.collector()];
    assert!(Collectors::start(Box::new(channels.clone()), same()).is_err());
}

#[test]
fn a_pass_ends_when_the_cursor_moves_for_ever_or_the_provider_asks_to_wait() {
    let status = |cursor: &str, rest: &str| {
        format!(
            "echo '{HEADER}'\necho '{}'\necho \"{{\\\"type\\\":\\\"status\\\",\\\"cursor\\\":\\\"{cursor}\\\",{}}}\"\n",
            message("team", 1, "null", "plan"),
            rest.replace('"', "\\\"")
        )
    };
    let (plugin, channels) = (Plugin::new(), MemoryChannels::default());
    let endless = status("$(date +%s%N)$$", r#""status":"ok""#);
    plugin.runs("null", &endless);
    let script = PLUGIN.replace("$1/$cursor", "$1/null");
    fs::write(plugin.0.join("plugin.sh"), script).unwrap();
    let pass = plugin.collect(&channels);
    assert_eq!((pass.batches, pass.more), (100, true));

    let limited = r#""status":"partial","code":"rate_limited","has_more":true"#;
    plugin.runs("null", &status("$(date +%s%N)$$", limited));
    let pass = plugin.collect(&channels);
    assert_eq!(pass.batches, 1);
    assert_eq!(pass.status, PassStatus::Partial(PassCode::RateLimited));
}

#[test]
fn a_batch_that_hangs_ends_with_the_time_of_the_pass() {
    let (plugin, channels) = (Plugin::new(), MemoryChannels::default());
    let more = r#"{"type":"status","status":"ok","cursor":"a","has_more":true}"#;
    plugin.answers("null", &[&message("team", 1, "null", "plan"), more]);
    plugin.runs("a", &format!("echo '{HEADER}'\nexec sleep 50\n"));
    let mut collector = plugin.collector();
    collector.limit = Duration::from_secs(2);
    let store: Channels = Box::new(channels.clone());
    let begun = Instant::now();
    let pass = collector.collect_once(&Mutex::new(store)).unwrap();
    assert!(begun.elapsed() < Duration::from_secs(20));
    assert_eq!(pass.status, PassStatus::Partial(PassCode::TimedOut));
    assert_eq!(channels.cursor(&source()).unwrap().as_deref(), Some("a"));
    // Such a limit would end every long batch early, so it is refused up front.
    assert!(Collectors::start(Box::new(channels), vec![collector]).is_err());
}

#[test]
fn what_an_earlier_batch_missed_is_not_hidden_by_the_last_one() {
    let (plugin, channels) = (Plugin::new(), MemoryChannels::default());
    let more = r#"{"type":"status","status":"ok","cursor":"a","has_more":true}"#;
    plugin.answers(
        "null",
        &["not json", &message("team", 1, "null", "x"), more],
    );
    let pass = plugin.collect(&channels);
    assert_eq!((pass.batches, pass.rejected), (2, 1));
    assert_eq!(pass.status, PassStatus::Partial(PassCode::Malformed));
    let incomplete = channels.incomplete().unwrap();
    assert_eq!(incomplete, [(source(), PassCode::Malformed)]);
}

#[test]
fn the_end_of_the_core_ends_a_plugin_that_hangs() {
    let (plugin, channels) = (Plugin::new(), MemoryChannels::default());
    plugin.runs("null", &format!("echo '{HEADER}'\nsleep 50\n"));
    let store = Box::new(channels.clone());
    let running = Collectors::start(store, vec![plugin.collector()]).unwrap();
    eventually(|| !plugin.requests().is_empty());
    let begun = Instant::now();
    drop(running);
    assert!(begun.elapsed() < Duration::from_secs(20));
    assert!(channels.incomplete().unwrap().is_empty());
}

#[test]
fn a_pushed_batch_or_an_excluded_source_does_not_move_the_cursor() {
    let (plugin, mut channels) = (Plugin::new(), MemoryChannels::default());
    let host = host(&channels, &Script::default());
    let ok = r#"{"type":"status","status":"ok","cursor":"a"}"#;
    let pushed = [HEADER, &message("team", 1, "null", "x"), ok].join("\n");
    host.push("batches?source=example%2Fowner", &pushed);
    assert_eq!(host.bodies("x").len(), 1);
    assert_eq!(channels.cursor(&source()).unwrap(), None);

    // The source is excluded while its plugin runs.
    let policy = channels.exclusions().unwrap();
    let batch = read_plugin_batch(pushed.as_bytes(), &source(), &policy, i64::MAX);
    assert_eq!(batch.cursor.as_deref(), Some("a"));
    channels.exclude(Exclusion::Source(source())).unwrap();
    let report = channels.store_batch(batch.clone(), SystemTime::now());
    assert_eq!(report.unwrap().excluded, 1);
    assert_eq!(channels.cursor(&source()).unwrap(), None);
    assert_eq!(plugin.collect(&channels).batches, 0);
    assert!(plugin.requests().is_empty(), "nothing runs for it");

    // An excluded room does not hold up the others.
    channels.include(&Exclusion::Source(source())).unwrap();
    channels.exclude(family()).unwrap();
    channels.store_batch(batch, SystemTime::now()).unwrap();
    assert_eq!(channels.cursor(&source()).unwrap().as_deref(), Some("a"));
}
