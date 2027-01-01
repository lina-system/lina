// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Finds the lines that repeat what was taken away. Psyche removes a withdrawn message and exact
//! copies of it. What the agent wrote from it goes too, and what has nothing to do with it stays.

use std::collections::{HashMap, HashSet};

use psyche_system::kit::evidence;
use psyche_system::session_journal::Entries;
use psyche_system::types::{Block, Entry, Item, Note, RunId, SessionKey, SourceRef};

use lina_contract::backend::{Fault, Uuid};

use super::{notes, research, session};
use crate::database::request_source;

/// The shortest quote: this many words in a row, with this many letters in all. A shorter match,
/// such as "yes" or "see you there", happens by chance.
const WORDS: usize = 3;
const LETTERS: usize = 18;
/// The shortest word that tells where a reply of one or two words comes from.
const TELLING: usize = 7;

/// What falls with the sources that were taken away.
pub(super) struct Taken {
    pub lines: Vec<SourceRef>,
    runs: HashSet<RunId>,
    last: Option<RunId>,
    lost: Lost,
}

impl Taken {
    /// Whether what the person saw of the last reply, to `request`, can repeat what was taken away.
    pub fn has_reply(&self, entries: &Entries, request: Uuid, text: &str) -> bool {
        let source = request_source(request);
        let requests = session::requests(entries);
        let is_taken = |run: &RunId| requests.get(run).is_some_and(|id| *id == source);
        self.runs.iter().any(is_taken)
            || self.lost.is_quoted(text)
            || self.follows(self.last) && self.lost.is_echoed(text)
    }

    fn follows(&self, before: Option<RunId>) -> bool {
        before.is_some_and(|run| self.runs.contains(&run))
    }
}

/// What the agent wrote in each run that belongs to what `lost` names, and in the runs of `whole`:
/// its replies, what was kept of stopped ones, prepared mails, and everything of the workers it
/// started, whose records `worker` reads. A run belongs to it when
///
/// - the notes of the run name the source, so the run was given it,
/// - or it quotes the text later, or answers a run that fell with nothing but words of it,
/// - or it prepared a mail again that fell.
///
/// Every other run stays, also when it came before or after. What is withdrawn already is left out.
pub(super) fn find(
    key: &SessionKey,
    entries: &Entries,
    whole: impl Fn(RunId) -> bool,
    lost: impl Fn(&str) -> bool,
    worker: impl Fn(&SessionKey) -> Result<Option<Entries>, Fault>,
) -> Result<Taken, Fault> {
    let withdrawn = entries.items.iter().filter_map(|item| match &item.event {
        Entry::Withdrawn { source } => Some(source.id.as_str()),
        _ => None,
    });
    let withdrawn: HashSet<_> = withdrawn.collect();
    let requests = session::requests(entries);
    let mut order = vec![];
    let mut runs: HashMap<RunId, Run> = HashMap::new();
    // The mark of a withdrawal has the number of the next run when none is going on.
    let mut begun = None;
    for item in &entries.items {
        match &item.event {
            Entry::Note(name, _) if name == notes::NAME => begun = Some(item.run),
            Entry::Withdrawn { source } => {
                if let Some(run) = begun.and_then(|run| runs.get_mut(&run)) {
                    run.ended.push(&source.id);
                }
            }
            _ => {}
        }
        let run = runs.entry(item.run).or_insert_with(|| {
            order.push(item.run);
            Run::default()
        });
        run.read(item, requests.get(&item.run).copied(), &lost);
    }
    let mut taken = Taken {
        lines: vec![],
        runs: HashSet::new(),
        last: None,
        lost: Lost::default(),
    };
    for run in runs.values() {
        run.stays.iter().for_each(|text| taken.lost.know(text));
    }
    let mut mails = Lost::default();
    for id in order {
        let run = &runs[&id];
        // Only from here on the agent can repeat them.
        for (from, text) in &run.lost {
            taken.lost.add(from, text);
        }
        // A withdrawal that broke off can have taken some of its lines.
        let mut written = run.written.iter();
        let is_begun = written.any(|(item, parts)| {
            sources(key, entries, item, *parts).any(|line| withdrawn.contains(line.id.as_str()))
        });
        let mut texts = run.texts.iter().copied();
        let mut prepared = run.mails.iter();
        let falls = whole(id)
            || run.was_given
            || is_begun
            || texts.any(|text| taken.lost.is_quoted(text))
            || prepared.any(|mail| taken.lost.is_quoted(mail) || mails.is_quoted(mail))
            || taken.follows(taken.last)
                && !run.has_messages
                && taken.lost.is_echoed(&run.said.join(" "));
        if falls {
            taken.runs.insert(id);
            // The mails come from what is lost at this point, and end with it.
            let from = taken.lost.texts.iter().flat_map(|lost| &lost.from);
            let from: Vec<_> = from.map(String::as_str).collect();
            run.mails.iter().for_each(|mail| mails.add(&from, mail));
            for (item, parts) in &run.written {
                taken.lines.extend(sources(key, entries, item, *parts));
                if let Some(start) = research::started(item)
                    && let Some(record) = worker(&start.child)?
                {
                    of_worker(&start.child, &record, &mut taken.lines);
                }
            }
        } else {
            run.texts.iter().for_each(|text| taken.lost.know(text));
        }
        // What was kept of a stopped reply belongs to that reply and not to the run it is told in.
        for (item, note) in &run.kept {
            let of = note.from.first().map(|from| from.id.as_str());
            let of_taken = |run: &RunId| requests.get(run).copied() == of;
            if of.is_some_and(&lost)
                || taken.runs.iter().any(of_taken)
                || taken.lost.is_quoted(&note.text)
            {
                taken.lines.extend(sources(key, entries, item, 1));
            }
        }
        if !run.said.is_empty() {
            taken.last = Some(id);
        }
        // A run that goes on after a withdrawal can still have the source in mind. Later ones
        // have not.
        taken.lost.end(&run.ended);
        mails.end(&run.ended);
    }
    taken
        .lines
        .retain(|line| !withdrawn.contains(line.id.as_str()));
    Ok(taken)
}

fn of_worker(key: &SessionKey, record: &Entries, lines: &mut Vec<SourceRef>) {
    for item in &record.items {
        // Its first message is what the agent asked it.
        let parts = match &item.event {
            Entry::Words(_) => 1,
            event => parts(event),
        };
        lines.extend(sources(key, record, item, parts));
    }
}

/// What one run was given and wrote.
#[derive(Default)]
struct Run<'a> {
    /// Its own notes name something that was taken away.
    was_given: bool,
    /// It was given messages of its own.
    has_messages: bool,
    /// What the person or a source said in it that was taken away, and what stays.
    lost: Vec<(Vec<&'a str>, String)>,
    stays: Vec<String>,
    /// The sources whose withdrawal was complete when it ended.
    ended: Vec<&'a str>,
    /// What the agent or one of its tools wrote, with the number of parts.
    written: Vec<(&'a Item, usize)>,
    /// Replies, results and what tools were called with.
    texts: Vec<&'a str>,
    /// Only the replies.
    said: Vec<&'a str>,
    mails: Vec<String>,
    kept: Vec<(&'a Item, &'a Note)>,
}

impl<'a> Run<'a> {
    fn read(&mut self, item: &'a Item, request: Option<&'a str>, lost: impl Fn(&str) -> bool) {
        let mut parts = parts(&item.event);
        match &item.event {
            Entry::Words(message) => {
                let from = request.filter(|id| lost(id)).into_iter().collect();
                self.heard(message.text.clone(), from);
                return;
            }
            Entry::Note(name, note) if name == notes::NAME => {
                if notes::is_kept(note) {
                    self.kept.push((item, note));
                    return;
                }
                let from = note.from.iter().map(|from| from.id.as_str());
                let from: Vec<_> = from.filter(|id| lost(id)).collect();
                self.was_given |= !from.is_empty();
                if let Some(text) = notes::message_body(note) {
                    self.has_messages = true;
                    self.heard(text, from);
                }
                if notes::is_of_agent(note) {
                    self.mails.push(notes::mail_text(note));
                    parts = 1;
                }
            }
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    match block {
                        Block::Text(text) => {
                            self.texts.push(text);
                            self.said.push(text);
                        }
                        Block::Call { args, .. } => self.texts.push(&args.0),
                        _ => {}
                    }
                }
            }
            Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } => self.texts.push(text),
            Entry::ChildSettled(child) => self.texts.push(&child.result),
            // It has no line of its own, but a record that falls with the run.
            Entry::ChildStarted(_) => {}
            _ => return,
        }
        self.written.push((item, parts));
    }

    /// `from` has the sources of the text that were taken away.
    fn heard(&mut self, text: String, from: Vec<&'a str>) {
        if from.is_empty() {
            self.stays.push(text);
        } else {
            self.lost.push((from, text));
        }
    }
}

/// The texts that were taken away, as far as the conversation had them by then. What the person or
/// another source says too, and what the agent said before by itself, does not count.
#[derive(Default)]
struct Lost {
    texts: Vec<LostText>,
    known: Phrases,
    known_words: HashSet<String>,
}

struct LostText {
    from: Vec<String>,
    phrases: Phrases,
    words: HashSet<String>,
    /// Those of the words that tell where a short reply comes from.
    telling: HashSet<String>,
}

impl Lost {
    fn know(&mut self, text: &str) {
        self.known.add(text);
        self.known_words.extend(words(text));
    }

    fn add(&mut self, from: &[&str], text: &str) {
        let mut phrases = Phrases::default();
        phrases.add(text);
        phrases.0.retain(|phrase| !self.known.0.contains(phrase));
        let words: HashSet<_> = words(text).into_iter().collect();
        let telling = words.iter().filter(|word| letters(word) >= TELLING);
        let telling = telling.filter(|word| !self.known_words.contains(*word));
        self.texts.push(LostText {
            from: from.iter().map(|id| (*id).to_owned()).collect(),
            phrases,
            telling: telling.cloned().collect(),
            words,
        });
    }

    fn end(&mut self, sources: &[&str]) {
        let is_ended = |id: &String| sources.contains(&id.as_str());
        self.texts.retain(|text| !text.from.iter().any(is_ended));
    }

    fn is_quoted(&self, text: &str) -> bool {
        self.texts.iter().any(|lost| lost.phrases.is_quoted(text))
    }

    /// Whether the text is nothing but words of one of them, such as only the name of a place.
    fn is_echoed(&self, text: &str) -> bool {
        let mut said = words(text);
        said.retain(|word| !word.chars().all(char::is_numeric));
        // Nothing in one or two words can be told from what anybody would say.
        let mut lost = self.texts.iter().filter(|lost| lost.words.len() >= WORDS);
        lost.any(|lost| {
            said.iter().all(|word| lost.words.contains(word))
                && said.iter().any(|word| lost.telling.contains(word))
        })
    }
}

/// Every [`WORDS`] words in a row of some texts.
#[derive(Default)]
struct Phrases(HashSet<Vec<String>>);

impl Phrases {
    fn add(&mut self, text: &str) {
        self.0
            .extend(words(text).windows(WORDS).map(<[String]>::to_vec));
    }

    fn is_quoted(&self, text: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let words = words(text);
        let mut start = None;
        words.windows(WORDS).enumerate().any(|(index, phrase)| {
            if !self.0.contains(phrase) {
                start = None;
                return false;
            }
            let start = *start.get_or_insert(index);
            let quote = &words[start..index + WORDS];
            quote.iter().map(|word| letters(word)).sum::<usize>() >= LETTERS
        })
    }
}

fn words(text: &str) -> Vec<String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words = words.filter(|word| !word.is_empty());
    words.map(str::to_lowercase).collect()
}

/// A syllable of Hangul, or a sign of Chinese or Japanese, says as much as two letters.
fn letters(word: &str) -> usize {
    let wide = |c: char| c >= '\u{1100}';
    word.chars().map(|c| if wide(c) { 2 } else { 1 }).sum()
}

/// How many parts of the line the agent or one of its tools wrote.
fn parts(event: &Entry) -> usize {
    match event {
        Entry::Answer { answer, .. } => answer.blocks.len(),
        Entry::ToolResult { .. } | Entry::LateTool { .. } | Entry::ChildSettled(_) => 1,
        _ => 0,
    }
}

fn sources(
    key: &SessionKey,
    entries: &Entries,
    item: &Item,
    parts: usize,
) -> impl Iterator<Item = SourceRef> {
    let line = evidence::source(key, item, &entries.origins);
    // The id ends with the number of the part.
    let start = line.id.strip_suffix('0').unwrap_or(&line.id).to_owned();
    (0..parts).map(move |part| SourceRef {
        id: format!("{start}{part}"),
        revision: line.revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::MESSAGE;

    fn lost(text: &str, stays: &str) -> Lost {
        let mut lost = Lost::default();
        lost.know(stays);
        lost.add(&[], text);
        lost
    }

    #[test]
    fn a_quote_is_found_in_other_words_around_it() {
        for (text, quote) in [
            (
                "dinner at the old harbour",
                "Mina wrote: Dinner at the OLD harbour!",
            ),
            (
                "토요일 저녁은 오래된 항구에서 먹자",
                "민아 님이 \"토요일 저녁은 오래된 항구에서\" 먹자고 했어요.",
            ),
        ] {
            assert!(lost(text, "").is_quoted(quote), "{quote}");
        }
        assert!(lost("dinner at the old harbour", "").is_echoed("Harbour."));
    }

    #[test]
    fn everyday_words_are_no_quote() {
        for (text, reply) in [
            ("네.", "네."),
            ("네.", "네. 내일 회의는 세 시입니다."),
            ("확인", "확인했습니다. 일정에 넣었어요."),
            ("확인했습니다", "확인했습니다."),
            ("Yes.", "Yes. The meeting is at three."),
            ("see you at the station", "I will see you at the office."),
            (
                "dinner at the old harbour",
                "Your dentist is at nine, before dinner.",
            ),
            ("fn main() {}", "Write `fn main() {}` first."),
        ] {
            let lost = lost(text, "");
            assert!(!lost.is_quoted(reply), "{text} in {reply}");
            assert!(!lost.is_echoed(reply), "{text} in {reply}");
        }
    }

    #[test]
    fn what_another_source_says_too_is_no_quote() {
        let text = "the ferry leaves at half past seven";
        let lost = lost(text, "Remember: the ferry leaves at half past seven.");
        assert!(!lost.is_quoted(text) && !lost.is_echoed("Leaves seven"));
    }

    /// The mark of the withdrawal is written, but the texts are not erased yet.
    #[test]
    fn a_reply_that_began_after_the_withdrawal_is_no_quote() {
        const TEXT: &str = "run cargo test --workspace --locked";
        let source = |id: &str| notes::source(id.into());
        let note = |text: String, from: &[&str]| {
            let from = from.iter().map(|id| source(id)).collect();
            let seen = psyche_system::types::Seen::ModelOnly;
            Entry::Note(notes::NAME.into(), Note { text, from, seen })
        };
        let says = |text: &str| Entry::Answer {
            request: 1,
            attempt: 1,
            answer: psyche_system::types::Answer {
                blocks: vec![Block::Text(text.into())],
                end: None,
                native_stop: None,
            },
        };
        let gone = format!("{MESSAGE}one");
        let outside = format!("[LINA] {}", serde_json::json!({ "text": TEXT }));
        let events = [
            (1, note("[LINA] first".into(), &["request/1"])),
            (1, note(outside, &[&gone])),
            (1, says("Somebody asks for tests.")),
            (2, note("[LINA] second".into(), &["request/2"])),
            // The mark of a withdrawal has the number of the next run when none is going on.
            (
                3,
                Entry::Withdrawn {
                    source: source(&gone),
                },
            ),
            (3, note("[LINA] third".into(), &["request/3"])),
            (3, says(TEXT)),
        ];
        let find_in = |second: &str| {
            let mut events = events.to_vec();
            events.insert(4, (2, says(second)));
            let items = events.into_iter().zip(1..).map(|((run, event), seq)| Item {
                seq,
                run: RunId(run),
                at: psyche_system::types::At(0),
                revision: 0,
                event,
            });
            let entries = Entries {
                items: items.collect(),
                utc_offsets: vec![],
                origins: vec![],
                withdrawn: Default::default(),
                launches: vec![],
            };
            let key = SessionKey {
                owner: psyche_system::types::Owner::new("p", "u", "a").unwrap(),
                name: "talk".into(),
            };
            let taken = find(&key, &entries, |_| false, |id| id == gone, |_| Ok(None)).unwrap();
            let mut runs: Vec<_> = taken.runs.iter().map(|run| run.0).collect();
            runs.sort_unstable();
            runs
        };
        assert_eq!(find_in(TEXT), [1, 2]);
        assert_eq!(find_in("It rains."), [1]);
    }
}
