//! Only uninterrupted, successful local reads are evidence of a read cycle.
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use lina_core::wire::frame::{Ask, Body, Tier};
use lina_core::wire::session::Event;
use sha2::{Digest, Sha256};

use crate::activity::Reducer;

#[derive(PartialEq)]
struct Source {
    path: PathBuf,
    version: (u64, u64, i64, i64),
}

impl Source {
    fn at(path: &Path) -> Option<Self> {
        let m = fs::symlink_metadata(path).ok()?;
        m.is_file().then(|| Self {
            path: path.to_owned(),
            version: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }

    fn local(work: &Path, ask: &Ask, warm: bool) -> Option<Self> {
        if ask.server.is_some()
            || ask.tier != Tier::Read
            || ask.arguments.keys().any(|k| k != "path" && k != "intent")
        {
            return None;
        }
        let [target] = ask.targets.as_deref()? else {
            return None;
        };
        let path = host_path(work, Path::new(target), warm);
        let requested = host_path(work, &work.join(ask.arguments.get("path")?.as_str()?), warm);
        // Selectors, links and files outside the task have no comparable local revision.
        if requested != path || !path.starts_with(work) || fs::canonicalize(&path).ok()? != path {
            return None;
        }
        Self::at(&path)
    }
}

fn host_path(work: &Path, path: &Path, warm: bool) -> PathBuf {
    if warm && let Ok(relative) = path.strip_prefix(crate::warm::WORK) {
        return work.join(relative);
    }
    path.to_owned()
}

#[derive(PartialEq)]
struct Sample {
    source: Source,
    digest: [u8; 32],
}

enum Invocation<'a> {
    Read(&'a Ask),
    Other,
}

// The engine asks before every child tool, including host tools. Only a parent
// host tool starts at ToolCall. Never deduplicate by model-generated call ID.
fn invocation(event: &Event) -> Option<Invocation<'_>> {
    match event {
        Event::Ask(ask) if ask.search => None,
        Event::Ask(ask) if !ask.subagent && ask.tool == "read" => Some(Invocation::Read(ask)),
        Event::Ask(_) | Event::Unasked(_) => Some(Invocation::Other),
        Event::ToolCall(call) if !call.subagent => Some(Invocation::Other),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Cycles {
    warm: bool,
    pending: Option<(String, Source)>,
    recent: VecDeque<Sample>,
}

impl Cycles {
    pub(super) fn new(warm: bool) -> Self {
        Self {
            warm,
            ..Default::default()
        }
    }
    pub(super) fn observe(&mut self, event: &Event, work: &Path, activity: &Reducer) -> bool {
        match invocation(event) {
            Some(Invocation::Read(ask)) => {
                if self.pending.take().is_some() {
                    self.recent.clear();
                }
                let source =
                    Source::local(work, ask, self.warm).filter(|_| activity.alone(&ask.call));
                let Some(source) = source else {
                    self.recent.clear();
                    return false;
                };
                let repeated = self.repeated(&source);
                self.pending = Some((ask.call.clone(), source));
                return repeated;
            }
            Some(Invocation::Other) => *self = Self::new(self.warm),
            None => {}
        }
        match event {
            Event::Read(read) => {
                let Some((call, source)) = self.pending.take() else {
                    return false;
                };
                // The original precedes presentation hints. A failed call emits no original.
                if read.call == call
                    && read.tool == "read"
                    && read.kind.as_str() == "file"
                    && host_path(work, Path::new(&read.source), self.warm) == source.path
                    && let Body::Text { text } = &read.body
                    && Source::at(&source.path).as_ref() == Some(&source)
                {
                    if self.recent.len() == 6 {
                        self.recent.pop_front();
                    }
                    self.recent.push_back(Sample {
                        source,
                        digest: Sha256::digest(text).into(),
                    });
                } else {
                    self.recent.clear();
                }
            }
            Event::Noted { .. }
            | Event::Subagent(_)
            | Event::Retry(_)
            | Event::CommandStarted { .. }
            | Event::CommandDeclared { .. }
            | Event::Held
            | Event::Stopped
            | Event::Settled { .. } => *self = Self::new(self.warm),
            _ => {}
        }
        false
    }

    fn repeated(&self, next: &Source) -> bool {
        let n = self.recent.len();
        // Three complete observations of A or AB, then another request for A.
        [1, 2].into_iter().any(|period| {
            n >= 3 * period
                && self.recent[n - period].source == *next
                && (n - 2 * period..n).all(|i| self.recent[i] == self.recent[i - period])
                && (n - period..n).all(|i| {
                    let source = &self.recent[i].source;
                    Source::at(&source.path).as_ref() == Some(source)
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use serde_json::json;

    fn ask(work: &Path) -> Ask {
        serde_json::from_value(json!({
            "call":"same", "id":"gate", "tool":"read", "arguments":{"path":"a"},
            "tier":"read", "targets":[work.join("a")]
        }))
        .unwrap()
    }

    #[test]
    fn warm_reads_follow_the_host_revision_across_resets() {
        let dir = TempDir::new("warm-read");
        let work = dir.path().canonicalize().unwrap();
        fs::write(work.join("a"), "unchanged").unwrap();
        let request = Event::Ask(ask(Path::new("/lina-work")));
        let result = Event::Read(
            serde_json::from_value(json!({
                "call":"same","tool":"read","kind":"file","source":"/lina-work/a","text":"unchanged"
            }))
            .unwrap(),
        );
        let activity = Reducer::new(vec![], 0);
        let mut cycles = Cycles::new(true);
        assert!(!cycles.observe(&Event::Held, &work, &activity));
        for _ in 0..3 {
            assert!(!cycles.observe(&request, &work, &activity));
            assert!(!cycles.observe(&result, &work, &activity));
        }
        assert!(cycles.observe(&request, &work, &activity));
        fs::write(work.join("a"), "changed content").unwrap();
        assert!(!cycles.observe(&result, &work, &activity));
        assert!(!cycles.observe(&request, &work, &activity));
    }

    #[test]
    fn parent_child_and_malformed_calls_count_once_even_with_one_id() {
        let mut child = ask(Path::new("/work"));
        child.subagent = true;
        let mut secondary = child.clone();
        secondary.search = true;
        let events = [
            Event::Ask(ask(Path::new("/work"))),
            Event::Ask(child),
            Event::ToolCall(
                serde_json::from_value(json!({
                    "id":"host", "call":"same", "tool":"lina_open", "arguments":{}, "subagent":true
                }))
                .unwrap(),
            ),
            Event::Unasked(
                serde_json::from_value(json!({
                    "call":"same", "tool":"invalid", "subagent":true
                }))
                .unwrap(),
            ),
            Event::Ask(secondary),
            Event::Rewrite {
                from: 0,
                lines: vec![],
                size: 0,
            },
        ];
        assert_eq!(events.iter().filter_map(invocation).count(), 3);
    }

    #[test]
    fn waits_and_unconfirmed_reads_break_the_cycle_even_when_text_repeats() {
        let dir = TempDir::new("read-cycle");
        let work = dir.path().canonicalize().unwrap();
        fs::write(work.join("a"), "unchanged").unwrap();
        let request = Event::Ask(ask(&work));
        let result = Event::Read(serde_json::from_value(json!({
            "call":"same", "tool":"read", "kind":"file", "source":work.join("a"), "text":"unchanged"
        })).unwrap());
        let child = Event::Subagent(
            serde_json::from_value(json!({
                "id":"child", "agent":"code", "state":"start", "model":"model", "tokens":0
            }))
            .unwrap(),
        );
        let mut activity = Reducer::new(vec![], 0);
        let mut cycles = Cycles::default();
        for boundary in [
            Event::Held,
            Event::CommandDeclared {
                call: "long".into(),
            },
            Event::Retry(
                serde_json::from_value(json!({
                    "id":"child", "from":"a", "to":"b", "reason":"unavailable"
                }))
                .unwrap(),
            ),
            Event::ToolCall(
                serde_json::from_value(json!({
                    "call":"act", "id":"host", "tool":"lina_act", "arguments":{"call":"begin"}
                }))
                .unwrap(),
            ),
            Event::Stopped,
        ] {
            for _ in 0..3 {
                assert!(!cycles.observe(&request, &work, &activity));
                assert!(!cycles.observe(&result, &work, &activity));
            }
            assert!(!cycles.observe(&boundary, &work, &activity));
            assert!(!cycles.observe(&result, &work, &activity));
        }
        activity.event(&child, super::super::now());
        for _ in 0..8 {
            assert!(!cycles.observe(&request, &work, &activity));
            assert!(!cycles.observe(&result, &work, &activity));
        }
    }
}
