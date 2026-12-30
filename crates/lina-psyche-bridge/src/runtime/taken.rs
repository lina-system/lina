// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Finds the lines that can repeat what was taken away. Psyche removes a withdrawn message and
//! exact copies of it, but the agent can say the same in any words, in every reply that saw it.

use std::collections::{HashMap, HashSet};

use psys_kit::evidence;
use psys_record::Entries;
use psys_types::{Entry, RunId, SessionKey, SourceRef};

use super::notes;

/// What the agent wrote while it saw a source that `lost` names, and in the runs of `whole`:
/// its replies, what was kept of stopped ones, and prepared mails. What it wrote in the runs after
/// the withdrawal is clean. What is withdrawn already is left out.
pub(super) fn lines(
    key: &SessionKey,
    entries: &Entries,
    whole: impl Fn(RunId) -> bool,
    lost: impl Fn(&str) -> bool,
) -> Vec<SourceRef> {
    let mut gone: HashMap<&str, Option<RunId>> = HashMap::new();
    // The mark of a withdrawal has the number of the next run when none is going on.
    let mut begun = None;
    let mut seen = HashSet::new();
    let mut found = vec![];
    for item in &entries.items {
        let parts = match &item.event {
            Entry::Withdrawn { source } => {
                gone.entry(&source.id).or_insert(begun);
                continue;
            }
            Entry::Note(name, note) if name == notes::NAME => {
                begun = Some(item.run);
                let from = note.from.iter().map(|from| from.id.as_str());
                seen.extend(from.filter(|id| lost(id)));
                // The others fall with their own source.
                usize::from(notes::is_of_agent(note))
            }
            Entry::Answer { answer, .. } => answer.blocks.len(),
            _ => continue,
        };
        // A run that goes on after the withdrawal can still have the source in mind.
        let in_mind = |id: &&str| gone.get(id).is_none_or(|run| *run == Some(item.run));
        if !seen.iter().any(in_mind) && !whole(item.run) {
            continue;
        }
        let line = evidence::source(key, item, &entries.origins);
        // The id ends with the number of the part.
        let start = line.id.strip_suffix('0').unwrap_or(&line.id);
        found.extend((0..parts).map(|part| SourceRef {
            id: format!("{start}{part}"),
            revision: line.revision,
        }));
    }
    found.retain(|line| !gone.contains_key(line.id.as_str()));
    found
}
