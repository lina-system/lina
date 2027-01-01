// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::num::NonZeroU64;
use std::time::SystemTime;

pub use crate::discord::read_discord_jsonl;
pub use crate::imessage::read_imessage_jsonl;
pub use crate::plugin::{
    MAX_BATCH_BYTES, MAX_LINE_BYTES, MAX_MESSAGES, PluginRequest, read_plugin_batch,
};
pub use crate::process::PluginCommand;
pub use crate::store::MemoryChannelStore;
pub use lina_contract::channels::*;

/// How many items a successful pass reported. Zero is a known empty pass;
/// unknown is a pass that did not report a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemCount {
    Count(u64),
    Unknown,
}

/// The latest successful pass for one channel on one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoodPass {
    pub at: SystemTime,
    pub items: ItemCount,
}

/// The latest failed pass for one channel on one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedPass {
    pub at: SystemTime,
    pub code: String,
}

/// The latest good and failed passes of one channel on one machine.
///
/// Both are retained independently. A report older than the stored report
/// of its kind is ignored, so out-of-order delivery cannot replace a newer
/// pass with an older one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelPass {
    pub channel: String,
    pub machine: String,
    latest_good: Option<GoodPass>,
    latest_failed: Option<FailedPass>,
    latest_gap: Option<ChannelGap>,
}

impl ChannelPass {
    pub fn new(channel: impl Into<String>, machine: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            machine: machine.into(),
            latest_good: None,
            latest_failed: None,
            latest_gap: None,
        }
    }

    /// Records a successful pass. Returns whether it became the latest.
    pub fn record_good(&mut self, at: SystemTime, items: ItemCount) -> bool {
        if self.latest_good.as_ref().is_some_and(|pass| at <= pass.at) {
            return false;
        }
        self.latest_good = Some(GoodPass { at, items });
        true
    }

    /// Records the pass of a batch. Only a complete one counts as good.
    pub fn record(&mut self, batch: &PluginBatch, at: SystemTime) -> bool {
        match batch.status {
            PassStatus::Complete => {
                self.record_good(at, ItemCount::Count(batch.messages.len() as u64))
            }
            PassStatus::Partial(code) | PassStatus::Failed(code) => {
                self.record_failed(at, code.as_str())
            }
        }
    }

    /// Records a failed pass. Returns whether it became the latest.
    pub fn record_failed(&mut self, at: SystemTime, code: impl Into<String>) -> bool {
        if self
            .latest_failed
            .as_ref()
            .is_some_and(|pass| at <= pass.at)
        {
            return false;
        }
        self.latest_failed = Some(FailedPass {
            at,
            code: code.into(),
        });
        true
    }

    /// A reader can report a gap even on a successful pass. Only the last
    /// reported interval is available, just like the provider cursor.
    pub fn record_gap(&mut self, gap: ChannelGap) -> bool {
        if gap.after.is_some_and(|start| start >= gap.before)
            || self
                .latest_gap
                .as_ref()
                .is_some_and(|old| old.before >= gap.before)
        {
            return false;
        }
        self.latest_gap = Some(gap);
        true
    }

    pub fn latest_gap(&self) -> Option<&ChannelGap> {
        self.latest_gap.as_ref()
    }

    /// An initial scan with no lower bound cannot locate a gap at a specific
    /// time. Neither a failure nor an empty result establishes one on its own.
    pub fn silence_at(&self, at: SystemTime) -> Silence<'_> {
        match self.latest_gap() {
            Some(gap)
                if gap
                    .after
                    .is_some_and(|start| start <= at && at < gap.before) =>
            {
                Silence::Gap(gap)
            }
            _ => Silence::NotKnown,
        }
    }

    pub fn latest_good(&self) -> Option<&GoodPass> {
        self.latest_good.as_ref()
    }

    pub fn latest_failed(&self) -> Option<&FailedPass> {
        self.latest_failed.as_ref()
    }
}

/// What kind of logged gap bounds a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapKind {
    /// Listed items the reader could not fetch; the count is known and positive.
    Unavailable { count: NonZeroU64 },
    /// Provider history the reader can no longer establish; the count is unknown.
    UnknownHistory,
}

/// An incomplete scan. When known, the scan interval is [after, before).
///
/// `after` is absent when the reader had no lower bound. A gap says that
/// items or coverage were not established, not that messages are missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelGap {
    pub after: Option<SystemTime>,
    pub before: SystemTime,
    pub kind: GapKind,
}

impl ChannelGap {
    pub fn unavailable(after: Option<SystemTime>, before: SystemTime, count: NonZeroU64) -> Self {
        Self {
            after,
            before,
            kind: GapKind::Unavailable { count },
        }
    }

    pub fn unknown_history(after: SystemTime, before: SystemTime) -> Self {
        Self {
            after: Some(after),
            before,
            kind: GapKind::UnknownHistory,
        }
    }
}

/// Evidence for an interval of silence, independent of pass item counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Silence<'a> {
    Gap(&'a ChannelGap),
    NotKnown,
}
