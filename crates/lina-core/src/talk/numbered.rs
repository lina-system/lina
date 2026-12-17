//! The owner's shorthand for a numbered list, "3 done, 4 already checked, add 12" (lina#7), read whole or not at all: a
//! message with any other word in it is an ordinary message, so a sentence that only mentions a number writes nothing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    Done,
    Add,
    Tomorrow,
    Drop,
    NotMine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Numbered {
    /// The list's name, when the person wrote one before the numbers: "Morning: 1 done".
    pub named: Option<String>,
    /// The message this one was sent as a reply to.
    pub reply_to: Option<String>,
    pub marks: Vec<(u32, Mark)>,
    pub owner_device: bool,
}

/// Longer phrases stand before the ones they start with.
const VERBS: &[(&str, Mark)] = &[
    ("already checked", Mark::Done),
    ("already handled", Mark::Done),
    ("already done", Mark::Done),
    ("already did", Mark::Done),
    ("already", Mark::Done),
    ("completed", Mark::Done),
    ("complete", Mark::Done),
    ("finished", Mark::Done),
    ("checked", Mark::Done),
    ("done", Mark::Done),
    ("이미 확인했어요", Mark::Done),
    ("이미 확인했어", Mark::Done),
    ("이미 확인", Mark::Done),
    ("이미 했어요", Mark::Done),
    ("이미 했어", Mark::Done),
    ("이미 완료", Mark::Done),
    ("이미 함", Mark::Done),
    ("완료했어요", Mark::Done),
    ("완료했어", Mark::Done),
    ("완료", Mark::Done),
    ("했어요", Mark::Done),
    ("했어", Mark::Done),
    ("끝났어", Mark::Done),
    ("끝냈어", Mark::Done),
    ("끝", Mark::Done),
    ("add", Mark::Add),
    ("추가해줘", Mark::Add),
    ("추가해 줘", Mark::Add),
    ("추가해", Mark::Add),
    ("추가", Mark::Add),
    ("tomorrow", Mark::Tomorrow),
    ("내일로", Mark::Tomorrow),
    ("내일", Mark::Tomorrow),
    ("doesn't matter", Mark::Drop),
    ("does not matter", Mark::Drop),
    ("not needed", Mark::Drop),
    ("drop", Mark::Drop),
    ("상관없어요", Mark::Drop),
    ("상관없어", Mark::Drop),
    ("필요없어요", Mark::Drop),
    ("필요없어", Mark::Drop),
    ("필요 없어", Mark::Drop),
    ("빼줘", Mark::Drop),
    ("빼", Mark::Drop),
    ("not mine", Mark::NotMine),
    ("내 일 아니야", Mark::NotMine),
    ("내 일 아님", Mark::NotMine),
    ("제 일 아니에요", Mark::NotMine),
];
const JOINING: &[&str] = &["and", "&", "그리고"];
const PARTICLES: &[char] = &['은', '는', '이', '가', '을', '를', '도'];
const LONGEST_RANGE: u32 = 50;

#[derive(Clone, Copy, Debug)]
enum Token {
    Number(u32),
    Verb(Mark),
    Break,
}

pub(crate) fn read(text: &str, reply_to: Option<String>, owner_device: bool) -> Option<Numbered> {
    let text = text.trim().replace('’', "'").to_lowercase();
    let (named, marks) = match marks(&text) {
        Some(marks) => (None, marks),
        None => {
            let (name, rest) = text.split_once(':')?;
            let name = name.trim();
            let name = name.strip_prefix("list ").unwrap_or(name).trim();
            if name.is_empty() {
                return None;
            }
            (Some(name.to_owned()), marks(rest)?)
        }
    };
    Some(Numbered {
        named,
        reply_to,
        marks,
        owner_device,
    })
}

fn word<'a>(text: &'a str, phrase: &str) -> Option<&'a str> {
    text.strip_prefix(phrase)
        .filter(|rest| !rest.starts_with(char::is_alphanumeric))
}

fn digits(text: &str) -> Option<(u32, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (1..=3)
        .contains(&end)
        .then(|| Some((text[..end].parse().ok()?, &text[end..])))?
}

fn tokens(mut text: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    loop {
        text = text.trim_start_matches([' ', '\t', '\r']);
        let Some(first) = text.chars().next() else {
            return Some(out);
        };
        if matches!(first, ',' | ';' | '.' | '!' | '\n') {
            out.push(Token::Break);
            text = &text[1..];
        } else if let Some((from, mut rest)) = digits(text) {
            let to = match rest.strip_prefix(['-', '~']).and_then(digits) {
                Some((to, after)) => {
                    rest = after;
                    to
                }
                None => from,
            };
            if to < from || to - from > LONGEST_RANGE {
                return None;
            }
            if let Some(after) = rest.strip_prefix('번') {
                rest = after.strip_prefix(PARTICLES).unwrap_or(after);
            } else {
                rest = rest.strip_prefix(['.', ')']).unwrap_or(rest);
                if !rest.is_empty() && !rest.starts_with([' ', '\t', '\r', '\n', ',', ';']) {
                    return None;
                }
            }
            out.extend((from..=to).map(Token::Number));
            text = rest;
        } else if let Some(rest) = JOINING.iter().find_map(|j| word(text, j)) {
            text = rest;
        } else {
            let (mark, rest) = VERBS
                .iter()
                .find_map(|(phrase, mark)| Some((*mark, word(text, phrase)?)))?;
            out.push(Token::Verb(mark));
            text = rest;
        }
    }
}

/// Numbers stand before their word ("1, 2 done") or after it ("add 1, 2"). Where both readings hold, as in
/// "add 1, 2, 3 done", neither is taken.
fn marks(text: &str) -> Option<Vec<(u32, Mark)>> {
    let tokens = tokens(text)?;
    let mut out: Vec<(u32, Mark)> = Vec::new();
    let mut waiting: Vec<u32> = Vec::new();
    // The word before the numbers of the clause just read, which numbers alone in the next clause may belong to.
    let mut before: Option<Mark> = None;
    for clause in tokens.split(|t| matches!(t, Token::Break)) {
        let mut rest = clause;
        while let Some(first) = rest.first() {
            let verb_first = match first {
                Token::Verb(mark) => Some(*mark),
                _ => None,
            };
            if verb_first.is_some() {
                rest = &rest[1..];
                if !waiting.is_empty() {
                    let mark = before?;
                    out.extend(waiting.drain(..).map(|n| (n, mark)));
                }
            }
            let count = rest
                .iter()
                .take_while(|t| matches!(t, Token::Number(_)))
                .count();
            let numbers = rest[..count].iter().filter_map(|t| match t {
                Token::Number(n) => Some(*n),
                _ => None,
            });
            let after = rest.get(count);
            match (verb_first, after) {
                (Some(mark), None) if count > 0 => {
                    out.extend(numbers.map(|n| (n, mark)));
                    before = Some(mark);
                    rest = &[];
                }
                (None, Some(Token::Verb(mark))) if waiting.is_empty() || before.is_none() => {
                    out.extend(waiting.drain(..).chain(numbers).map(|n| (n, *mark)));
                    before = None;
                    rest = &rest[count + 1..];
                }
                (None, None) => {
                    waiting.extend(numbers);
                    rest = &[];
                }
                _ => return None,
            }
        }
    }
    if !waiting.is_empty() {
        let mark = before?;
        out.extend(waiting.into_iter().map(|n| (n, mark)));
    }
    let mut seen: Vec<u32> = out.iter().map(|(n, _)| *n).collect();
    seen.sort_unstable();
    let repeated = seen.windows(2).any(|pair| pair[0] == pair[1]);
    (!out.is_empty() && !repeated).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::Mark::{Add, Done, Drop, NotMine, Tomorrow};
    use super::{marks, read};

    #[test]
    fn the_shorthand_is_read_whole_or_not_at_all() {
        for (text, expected) in [
            (
                "3 done, 4 already checked, add 12",
                vec![(3, Done), (4, Done), (12, Add)],
            ),
            ("1 done, 2 doesn't matter", vec![(1, Done), (2, Drop)]),
            (
                "1, 2 and 3 done; 4 tomorrow",
                vec![(1, Done), (2, Done), (3, Done), (4, Tomorrow)],
            ),
            (
                "drop 1, 2\nadd 5-6",
                vec![(1, Drop), (2, Drop), (5, Add), (6, Add)],
            ),
            ("1. done\n2. not mine", vec![(1, Done), (2, NotMine)]),
            (
                "1번은 완료, 2번 상관없어 3번 내일",
                vec![(1, Done), (2, Drop), (3, Tomorrow)],
            ),
        ] {
            assert_eq!(marks(&text.to_lowercase()), Some(expected), "{text}");
        }
        for text in [
            "2",
            "1 and 3 look good",
            "1 not done",
            "1 done?",
            "is 1 done",
            "add 1, 2, 3 done",
            "add 1 and 2 done",
            "1 done, 1 drop",
            "1 done, 2",
            "12/11 done",
            "done",
            "",
        ] {
            assert_eq!(marks(text), None, "{text}");
        }
        let named = read("List Morning: 1 done", None, true).unwrap();
        assert_eq!(named.named.as_deref(), Some("morning"));
        assert_eq!(read("Note: the 1 done", None, true), None);
    }
}
