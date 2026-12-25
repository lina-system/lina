//! Whether a goal's task may take the vault items it names, decided before its run is queued (lina#572).
//!
//! The ground is the person's own words on that goal: their decision on the newest message, by when it was said,
//! that names the item as a word of its own, not inside another word like `email` for `mail`. Words that say not to use it (`don't use mail`,
//! `mail 쓰지 마`) hold the task, however it was allowed before. An earlier use of the item, by this goal or any
//! other, is not a ground. Text the person did not write is none either: a file, a fetched page, or the question of a card. When
//! that question names the item, a clear yes takes it up, and any other answer holds the task, as does an answer the
//! person took back, unless the answer names the item itself. Archiving or deleting the item after those words were said withdraws them. Without a ground only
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
pub const NO_YES: &str = "held before it runs: the person was asked about this vault item last and has not clearly said yes";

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
        Some((w, Said::NoYes)) => Ground::Held {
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

/// What a message of the person says of an item it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Use,
    Refuse,
    /// The question of a card names it, and the answer is no clear yes.
    NoYes,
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
    "nope",
    "nah",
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
    "안 해",
    "안해",
    "안 할",
    "안할",
    "안 함",
    "안함",
    "필요 없",
    "필요없",
];

/// Words that say yes in an answer to a card.
const YES: &[&str] = &[
    "yes",
    "yep",
    "yeah",
    "yup",
    "ok",
    "okay",
    "sure",
    "course",
    "absolutely",
    "definitely",
    "certainly",
    "ahead",
    "do",
    "proceed",
    "approve",
    "approved",
    "allow",
    "allowed",
    "confirm",
    "confirmed",
    "네",
    "네네",
    "넵",
    "넹",
    "예",
    "응",
    "응응",
    "ㅇㅇ",
    "ㅇㅋ",
    "어",
    "그래",
    "그래요",
    "그럼",
    "그럼요",
    "물론",
    "물론이죠",
    "물론이지",
    "좋아",
    "좋아요",
    "좋습니다",
    "오케이",
    "돼",
    "돼요",
    "됩니다",
];
/// Korean verbs that say yes, alone or with one of the endings.
const YES_KO: &[&str] = &["승인", "허락", "허용", "진행"];
const YES_KO_ENDS: &[&str] = &[
    "",
    "해",
    "해요",
    "해줘",
    "해줘요",
    "해주세요",
    "함",
    "합니다",
    "할게",
    "할게요",
    "하자",
    "하세요",
    "해도",
];
/// Words that change nothing about a yes beside them.
const BESIDE_YES: &[&str] = &[
    "please",
    "thanks",
    "thank",
    "you",
    "it",
    "that",
    "this",
    "go",
    "of",
    "and",
    "then",
    "may",
    "can",
    "use",
    "sign",
    "in",
    "with",
    "for",
    "me",
    "now",
    "i",
    "해",
    "줘",
    "해줘",
    "해주세요",
    "해도",
    "주세요",
    "써도",
    "부탁해",
    "부탁해요",
    "부탁드려요",
    "부탁드립니다",
    "고마워",
    "고마워요",
    "감사합니다",
];

/// What the person says of the item: in their own words, or by their answer to the question that names it.
fn said_of(words: &Words<'_>, item: &str) -> Option<Said> {
    let asked = words.asked.and_then(|asked| named(asked, item));
    match (named(words.text, item), asked) {
        // "mail" to "Which account must I not open?" allows nothing.
        (Some(Said::Use), Some(Said::Refuse)) => Some(Said::Refuse),
        (Some(said), _) => Some(said),
        (None, Some(asked)) => Some(if says_yes(words.text) {
            asked
        } else {
            Said::NoYes
        }),
        (None, None) => None,
    }
}

/// Whether `answer` is a yes and nothing else. One unknown word is enough to hold the task, since a yes with a
/// condition or a denial starts like a plain one: `ok, later`, `허용 안 함`.
fn says_yes(answer: &str) -> bool {
    let answer = answer.to_lowercase();
    let yes = |w: &str| {
        YES.contains(&w)
            || YES_KO
                .iter()
                .filter_map(|verb| w.strip_prefix(verb))
                .any(|end| YES_KO_ENDS.contains(&end))
    };
    !answer.contains(['?', '？'])
        && each_word(&answer).any(yes)
        && each_word(&answer).all(|w| yes(w) || BESIDE_YES.contains(&w))
}

fn each_word(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
}

/// Whether `clause`, in small letters, holds a word that refuses.
fn refuses(clause: &str) -> bool {
    each_word(clause).any(|w| NOT_WORDS.contains(&w)) || NOT_KO.iter().any(|k| clause.contains(k))
}

/// Whether `text` names `item` and, if it does, whether a clause that names it says not to use it. A mention counts
/// only as a word of its own: the characters next to it are not ASCII letters or digits, `_` or `-`, so `email`,
/// `mailchimp` and `mail-2` do not name `mail`, while `mail을` and `"mail"` do. Case is ignored. A message that both
/// allows and refuses the item refuses it, and so does a clause that reads as a refusal only by chance (`no need to`):
/// a held task costs one question to the person, a wrong use costs a secret.
fn named(text: &str, item: &str) -> Option<Said> {
    let text = text.to_lowercase().replace('\u{2019}', "'");
    let item = item.to_lowercase();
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
    if !found {
        return None;
    }
    marked.push_str(&text[last..]);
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
            "mail은 안 해",
            "mail 로그인은 필요 없어",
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
    fn a_cards_question_counts_only_with_the_answer_the_person_gave_to_it() {
        let after_typed = |typed, answer, question| {
            let words = |decision, text, asked| Words {
                decision,
                text,
                asked,
                at: SystemTime::UNIX_EPOCH,
            };
            ground(
                "mail",
                [words(2, answer, Some(question)), words(1, typed, None)],
                None,
            )
        };
        let (held, allowed) = (
            |why, words| Ground::Held { why, words },
            |words| Ground::Allowed { words },
        );
        let may = "May I sign in with mail?";
        for yes in [
            "Yes",
            "Yes, please.",
            "ok",
            "Go ahead",
            "approve",
            "네",
            "응, 해줘",
            "승인할게",
            "허용",
            "해도 돼요",
            "좋습니다",
            "그럼요",
            "Of course",
            "Yes, you may sign in with it now",
        ] {
            assert_eq!(after_typed("Order chairs", yes, may), allowed(2), "{yes}");
        }
        // No clear yes: the task waits, also after an earlier yes.
        for no in [
            "No",
            "no, thanks",
            "nope",
            "cancel",
            "Yes, but not now",
            "ok, later",
            "Okay, cancel that",
            "Sure, nope",
            "Yes?",
            "아니요",
            "아닙니다",
            "안 돼",
            "취소",
            "허용 안 함",
            "허용안함",
            "승인 취소",
            "진행 보류",
            "응 안 해",
            "어, 잠깐만",
            "Green",
            "please",
            "",
        ] {
            assert_eq!(
                after_typed("Use mail", no, may),
                held(NO_YES, Some(2)),
                "{no}"
            );
        }
        // An answer that names the item is the person's own word on it.
        assert_eq!(
            after_typed("Order chairs", "mail", "Which account: mail or bank?"),
            allowed(2)
        );
        assert_eq!(
            after_typed("Use mail", "Not mail", "Which account?"),
            held(REFUSED, Some(2))
        );
        assert_eq!(
            after_typed(
                "Order chairs",
                "Yes",
                "Shall I leave mail alone and not open it?"
            ),
            held(REFUSED, Some(2))
        );
        assert_eq!(
            after_typed(
                "Order chairs",
                "mail",
                "Which account must I not open: mail or bank?"
            ),
            held(REFUSED, Some(2))
        );
        // A question that does not name the item says nothing of it.
        assert_eq!(
            after_typed("Use mail", "No", "Shall I order green ones?"),
            allowed(1)
        );
        assert_eq!(
            after_typed("Order chairs", "Yes", "Shall I order green ones?"),
            held(NO_WORDS, None)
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
