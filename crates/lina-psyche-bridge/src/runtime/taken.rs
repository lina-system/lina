// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Finds the replies that can repeat what was taken away. Psyche removes a withdrawn message and
//! exact copies of it, but a reply says the same in its own words.

use std::collections::{HashMap, HashSet};

use psys_kit::evidence;
use psys_record::Entries;
use psys_types::{Block, Entry, RunId, SessionKey, SourceRef};

use super::notes;

/// A shorter reply, such as "Noted.", tells nothing unless it has a word of the source.
const SHORT: usize = 24;
/// So many words in a row are a quote also in a later reply.
const QUOTE: usize = 4;

fn words(text: &str) -> Vec<String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words = words.filter(|word| !word.is_empty());
    words.map(str::to_lowercase).collect()
}

fn shares_a_word(source: &str, reply: &str) -> bool {
    let telling = |word: &String| {
        word.chars().count() >= if word.is_ascii() { 4 } else { 2 }
            || word.chars().any(|c| c.is_ascii_digit())
    };
    let source: HashSet<_> = words(source).into_iter().filter(telling).collect();
    words(reply).iter().any(|word| source.contains(word))
}

fn quotes(source: &str, reply: &str) -> bool {
    let (source, reply) = (words(source), words(reply));
    let length = source.len().min(QUOTE);
    // One or two short words are no quote.
    if source.iter().map(|word| word.len()).sum::<usize>() < 8 {
        return false;
    }
    let mut parts = source.windows(length);
    parts.any(|part| reply.windows(length).any(|other| other == part))
}

/// The replies that were made from a source that `lost` names, and those of the runs in `whole`.
/// Those that are withdrawn already are left out.
pub(super) fn replies(
    key: &SessionKey,
    entries: &Entries,
    whole: impl Fn(RunId) -> bool,
    lost: impl Fn(&str) -> bool,
) -> Vec<SourceRef> {
    let mut gone = HashSet::new();
    let mut said: HashMap<RunId, String> = HashMap::new();
    let mut given: HashMap<RunId, String> = HashMap::new();
    let mut quotable = vec![];
    for item in &entries.items {
        match &item.event {
            Entry::Withdrawn { source } => {
                gone.insert(source.id.as_str());
            }
            Entry::Words(message) if whole(item.run) => {
                given.entry(item.run).or_default().push_str(&message.text);
            }
            Entry::Note(name, note)
                if name == notes::NAME && note.from.iter().any(|from| lost(&from.id)) =>
            {
                // Nothing is left of the text when the source fell before.
                let text = notes::content(&note.text);
                let given = given.entry(item.run).or_default();
                given.push('\n');
                given.push_str(&text);
                quotable.push((item.run, text));
            }
            Entry::Answer { answer, .. } => {
                let said = said.entry(item.run).or_default();
                for block in &answer.blocks {
                    if let Block::Text(text) = block {
                        said.push_str(text);
                    }
                }
            }
            // Some models give their text only here in a readable form.
            Entry::Ended {
                answer: Some(answer),
                ..
            } => {
                let said = said.entry(item.run).or_default();
                if said.is_empty() {
                    said.push_str(answer);
                }
            }
            _ => {}
        }
    }
    let repeats = |run: RunId| {
        let Some(said) = said.get(&run) else {
            return false;
        };
        given
            .get(&run)
            .is_some_and(|given| said.chars().count() >= SHORT || shares_a_word(given, said))
            || quotable
                .iter()
                .any(|(from, text)| *from <= run && quotes(text, said))
    };
    let mut found = vec![];
    for item in &entries.items {
        let Entry::Answer { answer, .. } = &item.event else {
            continue;
        };
        if !repeats(item.run) {
            continue;
        }
        let line = evidence::source(key, item, &entries.origins);
        let start = line.id.trim_end_matches('0').to_owned();
        for part in 0..answer.blocks.len() {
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
    fn a_reply_repeats_a_source_by_its_words() {
        let source = "dinner at the old harbour, 오후 7시";
        assert!(shares_a_word(source, "Harbour."));
        assert!(shares_a_word(source, "오후"));
        assert!(!shares_a_word(source, "Noted. At the end."));
        assert!(quotes(source, "She wrote: \"at the old harbour\"."));
        assert!(!quotes(source, "The old town has a dinner."));
        assert!(!quotes("ok", "ok"));
        assert!(!quotes("", "anything"));
    }
}
