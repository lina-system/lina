// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Finds the lines that can repeat what was taken away. Psyche removes a withdrawn message and
//! exact copies of it, but a reply says the same in its own words, and a prepared mail too.

use std::collections::{HashMap, HashSet};

use psys_kit::evidence;
use psys_record::Entries;
use psys_types::{Block, Entry, Item, RunId, SessionKey, SourceRef};

use super::notes;
use super::session::{is_message, requests};
use crate::database::REPORT;

/// Say nothing about where a text comes from.
const COMMON: [&str; 42] = [
    "all", "and", "any", "are", "but", "can", "did", "for", "from", "get", "had", "has", "have",
    "her", "here", "his", "how", "its", "may", "not", "now", "one", "our", "out", "she", "that",
    "the", "there", "they", "this", "was", "what", "when", "who", "will", "with", "yes", "you",
    "your", "were", "been", "which",
];

/// What identifies the words of a text. Particles follow a Korean noun without a space, so its
/// first two syllables stand for it. Other scripts without spaces count by pairs.
fn keys(text: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        if word.is_ascii() {
            let number = word.bytes().any(|byte| byte.is_ascii_digit());
            if number || word.len() > 2 && !COMMON.contains(&word.as_str()) {
                keys.insert(word);
            }
            continue;
        }
        let letters: Vec<_> = word.chars().collect();
        let korean = letters.iter().any(|c| ('가'..='힣').contains(c));
        let pairs = letters.windows(2).map(|pair| pair.iter().collect());
        keys.extend(pairs.take(if korean { 1 } else { usize::MAX }));
    }
    keys
}

/// The readable text of a reply. Some models give it only at the end of the run.
fn said(items: &[Item]) -> HashMap<RunId, String> {
    let mut said: HashMap<RunId, String> = HashMap::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    if let Block::Text(text) = block {
                        said.entry(item.run).or_default().push_str(text);
                    }
                }
            }
            Entry::Ended {
                answer: Some(answer),
                ..
            } => {
                let said = said.entry(item.run).or_default();
                said.push('\n');
                said.push_str(answer);
            }
            _ => {}
        }
    }
    said
}

/// The replies and prepared mails that were made from a source that `lost` names, or from a
/// message whose run is in `whole`. Every one of a run that was given it counts. A later one
/// counts when it has a word that until then only the lost text had. What is withdrawn already is
/// left out.
pub(super) fn lines(
    key: &SessionKey,
    entries: &Entries,
    whole: impl Fn(RunId) -> bool,
    lost: impl Fn(&str) -> bool,
) -> Vec<SourceRef> {
    let said = said(&entries.items);
    let first = requests(entries);
    let mut gone = HashSet::new();
    let mut given: HashSet<RunId> = HashSet::new();
    // What the person and other messages say is no sign of the lost text.
    let mut known = HashSet::new();
    for item in &entries.items {
        match &item.event {
            Entry::Withdrawn { source } => {
                gone.insert(source.id.as_str());
            }
            Entry::Words(_) if whole(item.run) => {
                given.insert(item.run);
            }
            Entry::Words(message) => known.extend(keys(&message.text)),
            Entry::Note(name, note) if name == notes::NAME => {
                if note.from.iter().any(|from| lost(&from.id)) {
                    given.insert(item.run);
                } else if note.from.iter().any(|from| is_message(&from.id)) {
                    known.extend(keys(&notes::content(&note.text)));
                }
            }
            _ => {}
        }
    }
    let mut telling: HashSet<String> = HashSet::new();
    let mut arrived = HashSet::new();
    let mut found = vec![];
    for item in &entries.items {
        let repeats = |text: &str| {
            given.contains(&item.run) || keys(text).iter().any(|word| telling.contains(word))
        };
        let parts = match &item.event {
            Entry::Words(message) if whole(item.run) => {
                telling.extend(keys(&message.text).difference(&known).cloned());
                continue;
            }
            Entry::Note(name, note) if name == notes::NAME => {
                let from = |wanted: &dyn Fn(&str) -> bool| note.from.iter().any(|f| wanted(&f.id));
                if from(&lost) {
                    let words = keys(&notes::content(&note.text));
                    telling.extend(words.difference(&known).cloned());
                    continue;
                }
                // The first one ties the run to its request. The others here have a source that
                // decides about them.
                let arrival = arrived.insert(item.run) && first.contains_key(&item.run);
                if arrival || from(&is_message) || from(&|id| id.starts_with(REPORT)) {
                    continue;
                }
                usize::from(repeats(&note.text))
            }
            Entry::Answer { answer, .. } => {
                let text = said.get(&item.run).map_or("", String::as_str);
                if !repeats(text) {
                    // Its own words are no sign of the lost text later on either.
                    let own = keys(text);
                    known.extend(own);
                    continue;
                }
                answer.blocks.len()
            }
            _ => continue,
        };
        let line = evidence::source(key, item, &entries.origins);
        // The id ends with the number of the part.
        let start = line.id.strip_suffix('0').unwrap_or(&line.id).to_owned();
        for part in 0..parts {
            let id = format!("{start}{part}");
            if !gone.contains(id.as_str()) {
                let revision = line.revision;
                found.push(SourceRef { id, revision });
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_recognized_with_another_ending_or_case() {
        let source = keys("Dinner at the old harbour, 항구에서 7시, 港口で");
        let shares = |reply: &str| !source.is_disjoint(&keys(reply));
        assert!(shares("HARBOUR."));
        assert!(shares("항구로 가세요"));
        assert!(shares("港口"));
        assert!(!shares("Noted. That is at the end of it."));
    }
}
