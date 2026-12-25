//! Whether a goal's task may take the vault items it names, decided before its run is queued (lina#572).
//!
//! The ground is the person's own words on that goal: their decision on the newest message, by when it was said,
//! that names the item as a word of its own, not inside another word like `email` for `mail`. Words that say not to use it (`don't use mail`,
//! `mail 쓰지 마`) hold the task, however it was allowed before. An earlier use of the item, by this goal or any
//! other, is not a ground. Text the person did not write is none either: a file, a fetched page, or the question of a
//! card. The question only tells which item the card was about: when the answer to it does not itself name that item,
//! the task is held, a bare yes included, and a word of refusal anywhere in an answer holds it too. Archiving or deleting the item after those words were said withdraws them. Without a ground only
//! that task waits: nothing is read from the vault, no card opens, and the goal's other tasks go on. Goals reads the
//! words and records each verdict (crate::goals::run_queue); this says what they come to.

use std::time::SystemTime;

use crate::store::{StoreError, Transaction};

/// When the item was last archived or deleted through LINA.
const WITHDRAWN_AT: &str = "SELECT max(at) FROM permissions.secret_uses WHERE title = $1 AND action IN ('archive', 'delete')";

pub const ALLOWED: &str = "the person's words on this goal name this vault item";
pub const NO_WORDS: &str =
    "held before it runs: no words of the person on this goal name this vault item";
pub const WITHDRAWN: &str = "held before it runs: this vault item was archived or deleted after the person's words named it";
pub const REFUSED: &str = "held before it runs: the person's latest words on this goal that name this vault item say not to use it";
pub const NO_YES: &str = "held before it runs: the person's answer to a card about this vault item does not name it; ask again with answers that name the item, such as 'Use mail' and 'Do not use mail' for the item mail, or let the person write its name";

/// A decision of the person on the goal, what they typed in the message they said it in, and when they said it.
#[derive(Clone, Copy, Debug)]
pub struct Words<'a> {
    pub decision: i64,
    pub text: &'a str,
    /// The question of the card that `text` answers, which the agent wrote.
    pub asked: Option<&'a str>,
    pub at: SystemTime,
}

/// What the person's words come to for one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    /// The run may take the item, on these words.
    Allowed { words: i64 },
    /// The task waits, for this fixed reason, and on these words when some name the item.
    Held {
        why: &'static str,
        words: Option<i64>,
    },
}

/// The ground for `item` from the person's words on the goal, newest first, and when the item was last archived or
/// deleted through LINA. Only the latest words that name the item count.
pub fn ground<'a>(
    item: &str,
    words: impl IntoIterator<Item = Words<'a>>,
    withdrawn: Option<SystemTime>,
) -> Ground {
    let latest = words
        .into_iter()
        .find_map(|w| said_of(&w, item).map(|said| (w, said)));
    match latest {
        None => Ground::Held {
            why: NO_WORDS,
            words: None,
        },
        Some((w, Said::Refuse)) => Ground::Held {
            why: REFUSED,
            words: Some(w.decision),
        },
        Some((w, Said::Unnamed)) => Ground::Held {
            why: NO_YES,
            words: Some(w.decision),
        },
        Some((w, Said::Use)) if withdrawn.is_some_and(|at| at > w.at) => Ground::Held {
            why: WITHDRAWN,
            words: Some(w.decision),
        },
        Some((w, Said::Use)) => Ground::Allowed { words: w.decision },
    }
}

/// When the item titled `title` was last archived or deleted through LINA, which withdraws the words before it.
pub async fn withdrawn_at(
    tx: &Transaction<'_>,
    title: &str,
) -> Result<Option<SystemTime>, StoreError> {
    Ok(tx.query_one(WITHDRAWN_AT, &[&title]).await?.get(0))
}

/// What a message of the person says of an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Use,
    Refuse,
    /// It answers a card about the item without naming it.
    Unnamed,
}

/// Stands for each mention of the item, so no word of its title is read as a word of the message.
const MARK: char = '\u{1}';
/// Words that start a clause of their own, so `use mail but not bank` refuses only `bank`.
const BEFORE: &[&str] = &[
    " but ",
    " however",
    " instead of ",
    " except ",
    " rather than ",
];
/// Korean words that end a clause and refuse what comes before them (`bank 말고`, `bank 빼고`), or join two clauses.
const AFTER: &[&str] = &[
    "말고",
    "빼고",
    "대신",
    "제외하고",
    "하지만",
    "그런데",
    "근데",
];
const ENDS: [char; 8] = ['.', '!', '?', ';', ',', '\n', '。', '，'];
const NOT_WORDS: &[&str] = &[
    "not",
    "no",
    "never",
    "nor",
    "neither",
    "don't",
    "dont",
    "doesn't",
    "didn't",
    "won't",
    "wont",
    "can't",
    "cant",
    "cannot",
    "shouldn't",
    "mustn't",
    "isn't",
    "aren't",
    "stop",
    "avoid",
    "without",
    "except",
    "instead",
    "rather",
    "forbid",
    "forbidden",
    "refuse",
];
const NOT_KO: &[&str] = &[
    "지 마",
    "지마",
    "지 말",
    "지말",
    "금지",
    "대신",
    "안 돼",
    "안돼",
    "안 되",
    "안되",
    "말고",
    "빼",
    "제외",
    "않",
    "못 ",
    "못쓰",
    "못하",
    "그만",
    "멈춰",
    "안 써",
    "안 쓰",
    "안 열",
    "안 됩",
    "안됩",
    "아니요",
    "아뇨",
];

/// What the person says of the item. An answer to a card must name it itself, and is short enough that a word of refusal
/// anywhere in it refuses: `No, mail is private`.
fn said_of(words: &Words<'_>, item: &str) -> Option<Said> {
    let said = named(words.text, item);
    let Some(asked) = words.asked else {
        return said;
    };
    match said {
        Some(_) if mark(words.text, item).is_some_and(|answer| refuses(&answer)) => {
            Some(Said::Refuse)
        }
        None if named(asked, item).is_some() => Some(Said::Unnamed),
        said => said,
    }
}

/// Whether `text`, in small letters, holds a word that refuses.
fn refuses(text: &str) -> bool {
    let mut words = text.split(|c: char| !(c.is_alphanumeric() || c == '\''));
    words.any(|w| NOT_WORDS.contains(&w)) || NOT_KO.iter().any(|k| text.contains(k))
}

/// `text` in small letters with [`MARK`] for each mention of `item`, if it names it. A mention counts only as a word of
/// its own: the characters next to it are not ASCII letters or digits, `_` or `-`, so `email`, `mailchimp` and `mail-2`
/// do not name `mail`, while `mail을` and `"mail"` do. Case is ignored.
fn mark(text: &str, item: &str) -> Option<String> {
    let plain = |s: &str| s.to_lowercase().replace('\u{2019}', "'");
    let (text, item) = (plain(text), plain(item));
    let word =
        |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let (mut marked, mut last, mut found) = (String::new(), 0, false);
    for (at, _) in text.match_indices(&item) {
        let end = at + item.len();
        if !word(text[..at].chars().next_back()) && !word(text[end..].chars().next()) {
            marked.push_str(&text[last..at]);
            marked.push(MARK);
            (last, found) = (end, true);
        }
    }
    marked.push_str(&text[last..]);
    found.then_some(marked)
}

/// Whether `text` names `item` and, if it does, whether a clause that names it says not to use it. A message that both
/// allows and refuses the item refuses it, and so does a clause that reads as a refusal only by chance (`no need to`):
/// a held task costs one question to the person, a wrong use costs a secret.
fn named(text: &str, item: &str) -> Option<Said> {
    let mut marked = mark(text, item)?;
    for w in BEFORE {
        marked = marked.replace(w, &format!("\n{w}"));
    }
    for w in AFTER {
        marked = marked.replace(w, &format!("{w}\n"));
    }
    let mut clauses = marked.split(ENDS).filter(|c| c.contains(MARK));
    Some(if clauses.any(refuses) {
        Said::Refuse
    } else {
        Said::Use
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{Ground, NO_WORDS, NO_YES, REFUSED, Said, WITHDRAWN, Words, ground, named};

    #[test]
    fn the_item_inside_another_word_is_not_named() {
        for text in [
            "Check my email.",
            "Forward it to gmail",
            "Play the voicemail",
            "Sync the mailchimp list",
            "Restore mail_backup",
            "Open mail-2 now",
            "Use bigmail2 instead",
        ] {
            assert_eq!(named(text, "mail"), None, "{text}");
        }
        assert_eq!(
            named("Use the vendor-portal-old login", "vendor-portal"),
            None
        );
    }

    #[test]
    fn the_item_as_its_own_word_is_named_in_any_case_and_before_korean_particles() {
        for (text, item) in [
            ("Sign in with mail.", "mail"),
            ("Use MAIL for this", "mail"),
            ("Sign in with \"mail\", then report.", "mail"),
            ("mail을 써", "mail"),
            ("mail로 로그인해", "mail"),
            ("메일은 mail에서 확인해", "mail"),
            ("vendor-portal에서 받아", "vendor-portal"),
            (
                "Log in to (vendor-portal) and download the bill",
                "vendor-portal",
            ),
        ] {
            assert_eq!(named(text, item), Some(Said::Use), "{text}");
        }
    }

    #[test]
    fn words_that_say_not_to_use_the_item_refuse_it() {
        for text in [
            "Don't use mail.",
            "Don\u{2019}t use mail.",
            "Do not touch mail",
            "Never read mail for this goal",
            "You can't access mail",
            "Stop using mail",
            "Sign in without mail",
            "Avoid mail",
            "Not mail, please",
            "mail 쓰지 마",
            "mail 쓰지마",
            "mail은 사용하지 말아줘",
            "mail 사용 금지",
            "mail은 안 돼",
            "mail 열지 마",
            "mail 읽지 마세요",
            "mail은 빼고 진행해",
            "mail은 제외해",
            "mail 말고 다른 걸로 해",
            "Use mail. Actually, don't use mail.",
            "mail은 안 됩니다",
            "mail은 안됩니다",
            "아니요 mail은 개인 계정이에요",
            "아뇨 mail은 개인 계정이에요",
        ] {
            assert_eq!(named(text, "mail"), Some(Said::Refuse), "{text}");
        }
    }

    #[test]
    fn only_the_latest_words_that_name_the_item_decide_and_a_later_archive_withdraws_them() {
        let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let w = |decision, text, s| Words {
            decision,
            text,
            asked: None,
            at: at(s),
        };
        let newest_first = [
            w(3, "Forward it to my gmail", 30),
            w(2, "Don't use mail", 20),
            w(1, "Use mail", 10),
        ];
        let refused = Ground::Held {
            why: REFUSED,
            words: Some(2),
        };
        assert_eq!(ground("mail", newest_first, None), refused);
        let again = [w(4, "mail로 로그인해", 40), w(2, "Don't use mail", 20)];
        assert_eq!(ground("mail", again, None), Ground::Allowed { words: 4 });
        assert_eq!(
            ground("mail", again, Some(at(50))),
            Ground::Held {
                why: WITHDRAWN,
                words: Some(4)
            }
        );
        assert_eq!(
            ground("mail", again, Some(at(35))),
            Ground::Allowed { words: 4 }
        );
        assert_eq!(
            ground("mail", [w(5, "Check my email", 60)], None),
            Ground::Held {
                why: NO_WORDS,
                words: None
            }
        );
    }

    #[test]
    fn an_apostrophe_in_the_items_name_is_the_same_curly_or_straight() {
        for (text, item) in [
            ("Don\u{2019}t use Jun\u{2019}s mail", "Jun's mail"),
            ("Don't use Jun's mail", "Jun\u{2019}s mail"),
        ] {
            assert_eq!(named(text, item), Some(Said::Refuse), "{text}");
        }
    }

    #[test]
    fn an_answer_to_a_card_allows_only_an_item_it_names_and_refuses_with_any_word_of_refusal() {
        let after_typed = |typed, answer, asked| {
            let words = |decision, text, asked| Words {
                decision,
                text,
                asked,
                at: SystemTime::UNIX_EPOCH,
            };
            ground(
                "mail",
                [words(2, answer, Some(asked)), words(1, typed, None)],
                None,
            )
        };
        let held = |why| Ground::Held {
            why,
            words: Some(2),
        };
        let may = "May I sign in with mail?";
        for (asked, answer) in [
            (may, "Use mail"),
            (may, "mail을 써"),
            ("Which account?", "mail"),
        ] {
            assert_eq!(
                after_typed("Order chairs", answer, asked),
                Ground::Allowed { words: 2 },
                "{answer}"
            );
        }
        for no in [
            "Do not use mail",
            "No, mail is private",
            "아니요, mail은 개인 계정이에요",
            "Use mail. Actually, no.",
        ] {
            assert_eq!(after_typed("Use mail", no, may), held(REFUSED), "{no}");
        }
        // Without the item's name nothing allows it, whatever was said before. An answer taken back is empty.
        for unnamed in ["Yes", "네", "Go ahead", "No", "허용 안 함", "Later", ""] {
            assert_eq!(
                after_typed("Use mail", unnamed, may),
                held(NO_YES),
                "{unnamed}"
            );
        }
        // A card about something else says nothing of the item.
        assert_eq!(
            after_typed("Use mail", "No", "Shall I order green ones?"),
            Ground::Allowed { words: 1 }
        );
    }

    #[test]
    fn a_refusal_of_another_item_in_the_same_sentence_leaves_this_one_allowed() {
        for (text, refused, allowed) in [
            ("Don't use bank, use mail", "bank", "mail"),
            ("Use mail but not bank", "bank", "mail"),
            ("Use mail instead of bank", "bank", "mail"),
            ("bank 말고 mail 써", "bank", "mail"),
            ("bank 빼고 mail로 해", "bank", "mail"),
            ("bank는 쓰지 마. mail은 써도 돼", "bank", "mail"),
        ] {
            assert_eq!(named(text, refused), Some(Said::Refuse), "{text}");
            assert_eq!(named(text, allowed), Some(Said::Use), "{text}");
        }
    }
}
