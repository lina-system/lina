// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What changed, for clients that keep a screen or a terminal up to date. It
//! names what to read again and never carries the content.

use std::collections::VecDeque;

use crate::ids::Uuid;
use crate::json::Json;

/// A client further behind than this reads everything again.
const BACKLOG: usize = 500;

pub(crate) struct Feed {
    /// New at each start, so a cursor from before a restart is unknown.
    boot: String,
    last: u64,
    recent: VecDeque<Json>,
}

pub(crate) enum News {
    Batch { cursor: String, events: Vec<Json> },
    Resync { cursor: String },
}

impl News {
    pub(crate) fn json(&self) -> Json {
        match self {
            Self::Batch { cursor, events } => Json::object([
                ("cursor", cursor.as_str().into()),
                ("events", events.clone().into()),
            ]),
            Self::Resync { cursor } => {
                Json::object([("cursor", cursor.as_str().into()), ("resync", true.into())])
            }
        }
    }
}

impl Feed {
    pub(crate) fn new(boot: Uuid) -> Self {
        Self {
            boot: boot.simple(),
            last: 0,
            recent: VecDeque::new(),
        }
    }

    pub(crate) fn push(&mut self, source: &str, kind: &str, id: String, at: u64) {
        self.last += 1;
        self.recent.push_back(Json::object([
            ("source", source.into()),
            ("kind", kind.into()),
            ("id", id.into()),
            ("at", Json::Int((at / 1000) as i64)),
        ]));
        if self.recent.len() > BACKLOG {
            self.recent.pop_front();
        }
    }

    pub(crate) fn last(&self) -> u64 {
        self.last
    }

    /// A stream without a cursor starts at the newest change.
    pub(crate) fn open(&self, since: Option<&str>) -> (u64, News) {
        match since {
            None => self.after(self.last),
            Some(since) => self
                .parse(since)
                .map_or_else(|| self.resync(), |after| self.after(after)),
        }
    }

    /// Everything after `after`, with the position it leads to.
    pub(crate) fn after(&self, after: u64) -> (u64, News) {
        let behind = self
            .last
            .checked_sub(after)
            .and_then(|behind| usize::try_from(behind).ok())
            .filter(|behind| *behind <= self.recent.len());
        let Some(behind) = behind else {
            return self.resync();
        };
        let events = self
            .recent
            .range(self.recent.len() - behind..)
            .cloned()
            .collect();
        let cursor = self.cursor();
        (self.last, News::Batch { cursor, events })
    }

    fn resync(&self) -> (u64, News) {
        let cursor = self.cursor();
        (self.last, News::Resync { cursor })
    }

    fn cursor(&self) -> String {
        format!("{}.{}", self.boot, self.last)
    }

    fn parse(&self, since: &str) -> Option<u64> {
        let (boot, seq) = since.split_once('.')?;
        (boot == self.boot && seq.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| seq.parse().ok())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_replays_only_what_this_start_still_holds() {
        let mut feed = Feed::new(Uuid::random().unwrap());
        let (_, start) = feed.open(None);
        let News::Batch { cursor: start, .. } = start else {
            panic!("a new stream starts with a batch");
        };
        for i in 0..BACKLOG {
            feed.push("talk", "message", i.to_string(), 0);
        }
        let (_, all) = feed.open(Some(&start));
        assert!(matches!(all, News::Batch { events, .. } if events.len() == BACKLOG));
        feed.push("talk", "message", "one more".into(), 0);
        for unknown in [
            start.as_str(),
            "other.1",
            "",
            &format!("{}.9999", feed.boot),
            &format!("{}.+1", feed.boot),
        ] {
            assert!(
                matches!(feed.open(Some(unknown)), (_, News::Resync { .. })),
                "{unknown}"
            );
        }
        let (last, _) = feed.open(None);
        assert!(matches!(feed.after(last), (_, News::Batch { events, .. }) if events.is_empty()));
    }
}
