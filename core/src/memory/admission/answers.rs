//! What a message with no detail of its own states: nothing when it acknowledges the reply before
//! it, and the asked fact when it answers that reply's one direct yes/no question about the person.
//!
//! Only questions with a predicate listed here count: having a pet, living in a place, being a
//! nurse. Every other question may be an offer, a proposal or a request for consent, so a yes to it
//! stays an acknowledgement: a missed fact can be asked again while an invented agreement stays on
//! the page.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::{is_bare_acknowledgement, is_hangul};

static YES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:yes|yeah|yep|yup|네|예|응)\b\W*
        (?:(?:i|we)\s+(?P<own>do|did|am|was|are|were|have|had)\b|(?:(?P<there>있어요?|있습니다)|맞아요?|맞습니다)(?:\W|$))?
        (?P<rest>.*)$",
    )
    .unwrap()
});
static NO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:no|nope|nah|아니|아니요|아니오|아뇨)\b\W*
        (?:(?:i|we)(?:\s+|['’])(?P<own>do|did|am|m|was|are|were|have|had)(?:\s+not|n['’]t)\b
            |(?:(?P<there>없어요?|없습니다)|아니에요|아닙니다)(?:\W|$))?
        (?P<rest>.*)$",
    )
    .unwrap()
});

// What may follow the answer. "Yes, sounds good." approves something, and "No. Yes." takes the answer back.
static THANKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\W*(?:(?:thanks|thank you|고마워요?|고맙습니다|감사해요|감사합니다)\W*)?$")
        .unwrap()
});

// Signs that the reply shows a quote, a draft or a list of questions. Where it ends is not marked, so
// its question may be meant for someone else.
static QUOTE_OR_DRAFT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?imx)["“”„‘「『«\x60] | (?:^|\s)' | [:：](?:\D|$) | ^\s*(?:>|-{3,})
        |^[\ \t*_]*(?:[-*+•]|q?\d+[.)])[*_]*\s[^\n]*\z | ^(?:\ {4}|\t)\s*\S
        |\b(?:hi|hello|hey|dear)[\s,]+\w | 안녕하
        |\b(?:draft|template|example|questions|message|e?-?mail|letter|wrote|writes?|says?|said|asks?|asked)\b
        |초안|예시|예문|메시지|문자|메일|편지|번역|물었|물어"#,
    )
    .unwrap()
});

static ENGLISH_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:(?:and|also|by\s+the\s+way|btw|just\s+curious|out\s+of\s+curiosity|quick\s+question),?\s+)*
        (?P<aux>do|does|did|is|are|was|were|has|have)\s+(?:you|your\s+(?P<kin>
            sister|brother|mother|mom|father|dad|wife|husband|partner|son|daughter))
        (?P<ever>\s+ever)?\s+(?P<fact>.+)$",
    )
    .unwrap()
});
// The predicates that state a fact, by the auxiliary that asks for them. Each is matched to its end:
// "have a dog" is a fact, while "have a dog sitter booked" and "have a minute" are not listed.
static DOES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:
            have\ (?:(?:an?|one|two|three|\d+|only|more\ than|at\ least)\ )*
                (?:(?:dog|cat|pet|kid|son|daughter|brother|sister|sibling|car)s?|child(?:ren)?|allerg(?:y|ies))
            |live\ (?:alone|(?:in|near)\ [\p{L}'-]+(?:\ [\p{L}'-]+){0,2})
            |work\ (?:from\ home|(?:at|in|for)\ [\p{L}'-]+(?:\ [\p{L}'-]+){0,2})
            |smoke|drive
        )$",
    )
    .unwrap()
});
static IS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:married|single|divorced|retired|vegetarian|vegan|from\ [\p{L}'-]+(?:\ [\p{L}'-]+){0,2}
            |an?\ (?:nurse|doctor|teacher|student|engineer|parent|vegetarian|vegan))$",
    )
    .unwrap()
});
static HAS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:been to|lived in|worked (?:at|in|for)) [\p{L}'-]+(?: [\p{L}'-]+){0,2}$")
        .unwrap()
});
// Two claims in one question, or a word that takes its meaning from outside it.
static UNCLEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:and|or|but|if|it|this|that|these|those|here|there|them|he|she|his|her|their|same|i|me|my|we|(?-i:us)|our|you|your)\b",
    )
    .unwrap()
});
const VERBS: [(&str, &str, &str); 5] = [
    ("have", "has", "had"),
    ("live", "lives", "lived"),
    ("work", "works", "worked"),
    ("smoke", "smokes", "smoked"),
    ("drive", "drives", "drove"),
];

/// One Korean fact in one tense: what it can be about, and the verb as it is asked, affirmed and denied.
struct KoreanFact {
    nouns: &'static [&'static str],
    particles: &'static [&'static str],
    asked: &'static [&'static str],
    yes: &'static [&'static str],
    no: &'static [&'static str],
}

const PETS: &[&str] = &["강아지", "개", "고양이", "반려견", "반려묘", "반려동물"];
const RELATIONS: &[&str] = &[
    "강아지",
    "개",
    "고양이",
    "반려견",
    "반려묘",
    "반려동물",
    "자녀",
    "아이",
    "아들",
    "딸",
    "형제",
    "자매",
    "동생",
    "알레르기",
];
const PLACES: &[&str] = &[
    "서울",
    "부산",
    "대구",
    "인천",
    "광주",
    "대전",
    "울산",
    "세종",
    "제주",
    "제주도",
    "경기도",
    "강원도",
    "한국",
    "일본",
    "미국",
];
const SCHOOLS_AND_JOBS: &[&str] = &["학교", "대학교", "대학원", "회사", "직장", "교회"];
// 만 (only) and 도 (also, even) are left out of every list. A question may ask with 도, but no memory may add it.
const SUBJECT: &[&str] = &["", "이", "가", "은", "는"];
const OBJECT: &[&str] = &["", "을", "를", "은", "는"];
const PLACE: &[&str] = &["", "에"];
const ATTENDED: &[&str] = &["", "에", "을", "를"];

const KOREAN_FACTS: &[KoreanFact] = &[
    KoreanFact {
        nouns: RELATIONS,
        particles: SUBJECT,
        asked: &[
            "있으세요",
            "있으신가요",
            "있으시나요",
            "있나요",
            "있어요",
            "있습니까",
        ],
        yes: &["있다"],
        no: &["없다"],
    },
    KoreanFact {
        nouns: RELATIONS,
        particles: SUBJECT,
        asked: &["있으셨어요", "있으셨나요", "있었어요", "있었나요"],
        yes: &["있었다"],
        no: &["없었다"],
    },
    KoreanFact {
        nouns: PETS,
        particles: OBJECT,
        asked: &["키우세요", "키우시나요", "키우십니까", "키우나요", "키워요"],
        yes: &["키운다", "키우고 있다"],
        no: &["키우지 않는다", "안 키운다"],
    },
    KoreanFact {
        nouns: PETS,
        particles: OBJECT,
        asked: &["키우셨어요", "키우셨나요", "키웠어요", "키웠나요"],
        yes: &["키웠다"],
        no: &["키우지 않았다", "안 키웠다"],
    },
    KoreanFact {
        nouns: PLACES,
        particles: PLACE,
        asked: &[
            "사세요",
            "사시나요",
            "사십니까",
            "사나요",
            "살아요",
            "살고 계세요",
            "살고 있어요",
        ],
        yes: &["산다", "살고 있다"],
        no: &["살지 않는다", "안 산다"],
    },
    KoreanFact {
        nouns: PLACES,
        particles: PLACE,
        asked: &["사셨어요", "사셨나요", "살았어요", "살았나요"],
        yes: &["살았다"],
        no: &["살지 않았다", "안 살았다"],
    },
    KoreanFact {
        nouns: SCHOOLS_AND_JOBS,
        particles: ATTENDED,
        asked: &["다니세요", "다니시나요", "다니십니까", "다니나요", "다녀요"],
        yes: &["다닌다", "다니고 있다"],
        no: &["다니지 않는다", "안 다닌다"],
    },
    KoreanFact {
        nouns: SCHOOLS_AND_JOBS,
        particles: ATTENDED,
        asked: &["다니셨어요", "다니셨나요", "다녔어요", "다녔나요"],
        yes: &["다녔다"],
        no: &["다니지 않았다", "안 다녔다"],
    },
    KoreanFact {
        nouns: &["담배"],
        particles: OBJECT,
        asked: &["피우세요", "피우시나요", "피우십니까", "피우나요", "피워요"],
        yes: &["피운다"],
        no: &["피우지 않는다", "안 피운다"],
    },
    KoreanFact {
        nouns: &["담배"],
        particles: OBJECT,
        asked: &["피우셨어요", "피우셨나요", "피웠어요", "피웠나요"],
        yes: &["피웠다"],
        no: &["피우지 않았다", "안 피웠다"],
    },
    KoreanFact {
        nouns: &["결혼"],
        particles: &[""],
        asked: &["하셨어요", "하셨나요", "했어요", "했나요"],
        yes: &["했다"],
        no: &["하지 않았다", "안 했다"],
    },
];
static KOREAN_LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:(?:혹시|그런데|근데|그리고|참|아)[,\s]+)+").unwrap());

// The word that names the person. It may be any name, so another person's name is not noticed.
static ENGLISH_PERSON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:the (?:person|user|owner)|[\p{L}-]+)$").unwrap());
static NO_PERSON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:nobody|no-one|none|neither|nothing|everybody|everyone|somebody|someone|anybody|anyone|he|she|they|it)$").unwrap()
});
static KOREAN_PERSON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:이 )?\p{L}+[은는] ").unwrap());

/// The words `text` may rest on: the message itself, joined by the question it answers with a bare
/// yes or no. `None` when the message only acknowledges `reply`.
pub(crate) fn stated_words<'a>(
    text: &str,
    own_words: &'a str,
    reply: &str,
) -> Option<Cow<'a, str>> {
    if let Some(question) = answered_question(text, own_words, reply) {
        return Some(format!("{own_words}\n{question}").into());
    }
    (!is_bare_acknowledgement(own_words)).then_some(own_words.into())
}

fn answered_question<'r>(text: &str, own_words: &str, reply: &'r str) -> Option<&'r str> {
    let (affirmed, own) = bare_answer(own_words)?;
    let question = closing_question(reply)?;
    let restated = if question.contains(is_hangul) {
        // Korean leaves the subject out, so a sentence before the question may say whom it is about.
        let before = reply.rsplit_once(question)?.0;
        // "있어요" and "없어요" answer in the present; an English "I did" fits no Korean question.
        let as_asked = own.is_none_or(|own| {
            own.starts_with(['있', '없'])
                && text
                    .trim_end()
                    .trim_end_matches('.')
                    .ends_with(["있다", "없다"])
        });
        !before.contains(char::is_alphanumeric)
            && as_asked
            && restates_korean(text, question, affirmed)
    } else {
        own.is_none_or(|own| answers_as_asked(own, question))
            && restates_english(text, question, affirmed)
    };
    restated.then_some(question)
}

/// The answer, and the verb the person gave with it ("did" in "Yes, I did", "있어요" in "네, 있어요").
fn bare_answer(own_words: &str) -> Option<(bool, Option<&str>)> {
    let own_words = own_words.trim();
    [(&YES, true), (&NO, false)]
        .into_iter()
        .find_map(|(pattern, affirmed)| {
            let found = pattern.captures(own_words)?;
            THANKS.is_match(&found["rest"]).then(|| {
                let own = found.name("own").or_else(|| found.name("there"));
                (affirmed, own.map(|own| own.as_str()))
            })
        })
}

/// Whether "I did" or "I am" answers this question about the person: "Yes, I was." to "Are you married?" does not.
fn answers_as_asked(own: &str, question: &str) -> bool {
    let Some(asked) = ENGLISH_QUESTION.captures(question) else {
        return false;
    };
    let asked_with = asked["aux"].to_lowercase();
    asked.name("kin").is_none()
        && match own.to_lowercase().as_str() {
            "do" => asked_with == "do",
            "have" => matches!(asked_with.as_str(), "do" | "have"),
            "am" | "m" | "are" => asked_with == "are",
            "did" | "had" => asked_with == "did",
            "was" | "were" => asked_with == "were",
            _ => false,
        }
}

/// The reply's closing question, when it is the only one asked and the person is the one asked. After
/// two questions, or a remark that follows the question, nobody can tell what a bare yes is for.
fn closing_question(reply: &str) -> Option<&str> {
    let is_mark = |c: char| matches!(c, '?' | '？');
    let asked = reply
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !is_mark(c))
        .strip_suffix(is_mark)?
        .trim_end_matches(is_mark);
    if asked.contains(is_mark) || QUOTE_OR_DRAFT.is_match(asked) {
        return None;
    }
    let question = asked.rsplit(['.', '!', '\n', '。', '！', '…']).next()?;
    Some(question.trim_matches([' ', '*', '_']))
}

/// Whether `text` is the whole question turned into a statement: a listed fact, in the tense asked, with
/// every other word kept in place. "Yes" to "Were you married?" does not say that the person is
/// married, and "no" to "Do you only have a dog?" does not say that they have none.
fn restates_english(text: &str, question: &str, affirmed: bool) -> bool {
    let Some(asked) = ENGLISH_QUESTION.captures(question) else {
        return false;
    };
    let fact = plain(&asked["fact"]);
    let (helper, listed) = match asked["aux"].to_lowercase().as_str() {
        "do" | "does" => ("does", &DOES),
        "did" => ("did", &DOES),
        "is" | "are" => ("is", &IS),
        "was" | "were" => ("was", &IS),
        _ => ("has", &HAS),
    };
    let ever = asked.name("ever").is_some();
    if (ever && helper != "has") || UNCLEAR.is_match(&asked["fact"]) || !listed.is_match(&fact) {
        return false;
    }
    let verb = VERBS
        .iter()
        .find(|(base, ..)| fact.split(' ').next() == Some(base));
    let expected = match verb {
        Some((base, present, past)) if affirmed => {
            let verb = if helper == "did" { past } else { present };
            format!(" {verb}{}", &fact[base.len()..])
        }
        _ if affirmed => format!(" {helper} {fact}"),
        _ => format!(" {helper} not {fact}"),
    };
    let mut said = plain(text);
    if ever {
        said = said.replacen(" has never ", " has not ", 1);
    }
    let person = said.strip_suffix(&expected);
    match asked.name("kin") {
        Some(kin) => person.and_then(|p| p.strip_suffix(&format!("'s {}", plain(kin.as_str())))),
        None => person,
    }
    .is_some_and(|person| ENGLISH_PERSON.is_match(person) && !NO_PERSON.is_match(person))
}

/// One spelling for both sides: contractions of "not" written out, and "any" dropped, which only a
/// question or a denial carries.
fn plain(text: &str) -> String {
    let text = text.to_lowercase().replace('’', "'").replace("n't", " not");
    text.trim_end()
        .trim_end_matches('.')
        .split_whitespace()
        .filter(|&word| word != "any")
        .collect::<Vec<_>>()
        .join(" ")
}

fn restates_korean(text: &str, question: &str, affirmed: bool) -> bool {
    let question = KOREAN_LEAD.replace(question, "");
    let text = text.trim().trim_end_matches('.');
    let Some(person) = KOREAN_PERSON.find(text) else {
        return false;
    };
    let said = &text[person.end()..];
    KOREAN_FACTS.iter().any(|fact| {
        let verbs = if affirmed { fact.yes } else { fact.no };
        // The question as it stands comes first: 제주도 ends in 도 itself.
        fact.noun(&question, fact.asked, "")
            .or_else(|| fact.noun(&question, fact.asked, "도"))
            .is_some_and(|noun| fact.noun(said, verbs, "") == Some(noun))
    })
}

impl KoreanFact {
    /// The listed noun that `clause` is about, when it is only that noun, its particle with `also` after it, and one of
    /// `verbs`.
    fn noun(&self, clause: &str, verbs: &[&str], also: &str) -> Option<&'static str> {
        verbs.iter().find_map(|verb| {
            let object = clause.strip_suffix(verb)?.trim_end();
            self.nouns.iter().copied().find(|noun| {
                object
                    .strip_prefix(noun)
                    .and_then(|rest| rest.strip_suffix(also))
                    .is_some_and(|particle| self.particles.contains(&particle))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_answer_states_the_one_fact_it_was_asked_and_nothing_else() {
        let mut wrong = Vec::new();
        for (reply, own, text) in [
            ("Do you have a dog?", "Yes.", "Rowan has a dog."),
            (
                "Nice! Do you have a dog? 🐶",
                "Yeah, thanks!",
                "Rowan has a dog.",
            ),
            (
                "Do you live in the US?",
                "Yes, I do.",
                "The person lives in the US.",
            ),
            (
                "Have you ever been to Japan?",
                "Yep",
                "The person has been to Japan.",
            ),
            (
                "Is your sister a nurse?",
                "Yes.",
                "The person's sister is a nurse.",
            ),
            (
                "Do you have a dog?",
                "No.",
                "The person does not have a dog.",
            ),
            ("Are you married?", "No, I'm not.", "Rowan isn't married."),
            ("혹시 강아지 키우세요?", "네.", "주인은 강아지를 키운다."),
            (
                "강아지 키우세요?",
                "아니요.",
                "주인은 강아지를 키우지 않는다.",
            ),
            ("서울에 사세요?", "네, 맞아요.", "주인은 서울에 산다."),
            (
                "고양이가 있나요?",
                "아니요, 없어요.",
                "주인은 고양이가 없다.",
            ),
            ("결혼하셨어요?", "네, 고마워요.", "주인은 결혼했다."),
            ("Were you married?", "Yes.", "Rowan was married."),
            ("Did you have a dog?", "Yes.", "Rowan had a dog."),
            (
                "Do you have more than two kids?",
                "Yes.",
                "Rowan has more than two kids.",
            ),
            (
                "Do you have any pets?",
                "No.",
                "Rowan does not have any pets.",
            ),
            (
                "Do you work at a bakery?",
                "Yes.",
                "Rowan works at a bakery.",
            ),
            ("담배 피우셨어요?", "네.", "주인은 담배를 피웠다."),
            (
                "고양이도 키우세요?",
                "아니요.",
                "주인은 고양이를 키우지 않는다.",
            ),
            ("부산에도 사세요?", "네.", "주인은 부산에 산다."),
            ("제주도 사세요?", "네.", "주인은 제주도에 산다."),
            ("회사 다니세요?", "네.", "주인은 회사에 다닌다."),
            ("Do you have a car?", "Yes, I have.", "Rowan has a car."),
            ("Did you smoke?", "Yes, I did.", "Rowan smoked."),
        ] {
            if stated_words(text, own, reply).is_none_or(|words| words == own) {
                wrong.push(format!("not kept: {reply} / {own} / {text}"));
            }
        }
        for (reply, own, text) in [
            // Offers, proposals, consent, the agent's own reading, and unclear questions.
            (
                "Would you like the Saturday class?",
                "Yes.",
                "Rowan wants the Saturday class.",
            ),
            (
                "Do you want the Saturday class?",
                "Yes.",
                "Rowan wants the Saturday class.",
            ),
            (
                "Do you agree to the $85 deposit?",
                "Yes.",
                "Rowan agreed to the $85 deposit.",
            ),
            (
                "Are you okay with Saturday?",
                "Yes.",
                "Rowan is okay with Saturday.",
            ),
            ("So you love pottery?", "Yes.", "Rowan loves pottery."),
            ("You have a dog, right?", "Yes.", "Rowan has a dog."),
            (
                "Do you have a dog or a cat?",
                "Yes.",
                "Rowan has a dog or a cat.",
            ),
            (
                "Do you have a dog? Do you have a cat?",
                "Yes.",
                "Rowan has a cat.",
            ),
            (
                "Do you have a dog? I can book a sitter.",
                "Yes.",
                "Rowan has a dog.",
            ),
            ("You have a dog.", "Yes.", "Rowan has a dog."),
            (
                "토요일 수업을 예약할까요?",
                "네.",
                "주인은 토요일 수업을 예약한다.",
            ),
            (
                "토요일 수업 들으실래요?",
                "네.",
                "주인은 토요일 수업을 듣는다.",
            ),
            (
                "토요일 수업은 어떠세요?",
                "네.",
                "주인은 토요일 수업을 듣는다.",
            ),
            (
                "도자기를 좋아하시는군요?",
                "네.",
                "주인은 도자기를 좋아한다.",
            ),
            ("도자기를 좋아하시죠?", "네.", "주인은 도자기를 좋아한다."),
            (
                "Do you give permission to email the studio?",
                "Yes.",
                "Rowan gives permission to email the studio.",
            ),
            (
                "Do you permit the $85 non-refundable deposit?",
                "Yes.",
                "Rowan permits the $85 non-refundable deposit.",
            ),
            (
                "Do you allow emails to the studio?",
                "Yes.",
                "Rowan allows emails to the studio.",
            ),
            (
                "Are you cool with the $85 non-refundable deposit?",
                "Yes.",
                "Rowan is cool with the $85 non-refundable deposit.",
            ),
            (
                "Are you in for the Saturday class at Clayworks?",
                "Yes.",
                "Rowan is in for the Saturday class at Clayworks.",
            ),
            (
                "Do you have a dog sitter for Saturday?",
                "Yes.",
                "Rowan has a dog sitter for Saturday.",
            ),
            (
                "계약 조건을 수락하시나요?",
                "네.",
                "주인은 계약 조건을 수락한다.",
            ),
            (
                "이메일 발송을 허용하시나요?",
                "네.",
                "주인은 이메일 발송을 허용한다.",
            ),
            (
                "보증금 결제에 찬성하세요?",
                "네.",
                "주인은 보증금 결제에 찬성한다.",
            ),
            ("커피 한잔 하세요?", "네.", "주인은 커피 한잔 한다."),
            // A question in a quote, a draft or a list for someone else.
            (
                "Here is the draft for Ann:\n\nHi Ann. Are you a vegetarian?",
                "Yes, sounds good.",
                "Rowan is a vegetarian.",
            ),
            (
                "Ann wrote:\nDo you have a dog?",
                "Yes, thanks.",
                "Rowan has a dog.",
            ),
            (
                "Ann was here.\n> Nice place. Do you have a dog?",
                "Yes.",
                "Rowan has a dog.",
            ),
            (
                "For Ann.\n1. Do you have a dog?",
                "Yes.",
                "Rowan has a dog.",
            ),
            // A factual question acknowledged rather than answered.
            ("Do you have a dog?", "Okay, thanks.", "Rowan has a dog."),
            ("강아지 키우세요?", "알겠어요.", "주인은 강아지를 키운다."),
            // Another fact, part of the question, or the opposite answer.
            ("Do you have a dog?", "Yes.", "Rowan lives in Paris."),
            ("Do you live in Paris?", "Yes.", "Rowan lives in Lyon."),
            ("Do you have a dog allergy?", "Yes.", "Rowan has a dog."),
            ("Do you have a dog?", "Yes.", "Rowan has a dog named Rex."),
            ("Do you have a dog?", "Yes.", "Rowan wants a dog."),
            ("Do you have a dog?", "Yes.", "Rowan's sister has a dog."),
            ("강아지 키우세요?", "네.", "주인은 강아지 비스킷을 키운다."),
            ("Do you have a dog?", "Yes.", "Rowan does not have a dog."),
            ("강아지 키우세요?", "네.", "주인은 강아지를 키우지 않는다."),
            ("술 끊으셨어요?", "네.", "주인은 술을 마신다."),
            ("서울에 사세요?", "네.", "주인은 서울을 사랑한다."),
            ("서울에 사세요?", "네.", "주인은 서울에서 사업한다."),
            ("학교에 가요?", "네.", "주인은 학교에 있다."),
            // Another tense, or a limiting word dropped.
            ("Were you married?", "Yes.", "Rowan is married."),
            ("Did you have a dog?", "Yes.", "Rowan has a dog."),
            ("담배 피우셨어요?", "네.", "주인은 담배를 피운다."),
            (
                "Do you have more than two kids?",
                "Yes.",
                "Rowan has two kids.",
            ),
            (
                "Do you have a dog/cat?",
                "Yes.",
                "Rowan has a dog and a cat.",
            ),
            ("강아지만 키우세요?", "네.", "주인은 강아지를 키운다."),
            (
                "I will send Ann this.\n\nAre you a vegetarian?",
                "Yes, sounds good.",
                "Rowan is a vegetarian.",
            ),
            (
                "For Ann.\n**1.** Do you have a dog?",
                "Yes.",
                "Rowan has a dog.",
            ),
            (
                "For Ann.\nQ1. Do you have a dog?",
                "Yes.",
                "Rowan has a dog.",
            ),
            (
                "I will send Ann this.\n\n    Are you a vegetarian?",
                "Yes.",
                "Rowan is a vegetarian.",
            ),
            (
                "앤에게 이렇게 보낼게요.\n\n강아지 키우세요?",
                "네, 좋아요.",
                "주인은 강아지를 키운다.",
            ),
            (
                "어머니 이야기 잘 들었어요. 서울에 사세요?",
                "네.",
                "주인은 서울에 산다.",
            ),
            (
                "따님이 열 살이군요. 학교 다녀요?",
                "네.",
                "주인은 학교에 다닌다.",
            ),
            (
                "Have you been to her studio?",
                "Yes.",
                "Rowan has been to her studio.",
            ),
            ("Do you have a dog?", "Yes.", "Nobody has a dog."),
            ("Do you have a dog?", "Yes.", "No-one has a dog."),
            ("Do you have a dog?", "Yes.", "Neither has a dog."),
            (
                "서울에 사세요. 어머니 말이에요. 서울에 사세요?",
                "네.",
                "주인은 서울에 산다.",
            ),
        ] {
            if stated_words(text, own, reply).is_some() {
                wrong.push(format!("not refused: {reply} / {own} / {text}"));
            }
        }
        // An answer in another tense, one taken back, or a word added: it may only keep its own words.
        for (reply, own, text) in [
            ("Are you married?", "Yes, I was.", "Rowan is married."),
            ("Do you smoke?", "Yes, I did.", "Rowan smokes."),
            ("Do you have a dog?", "Yes, I had.", "Rowan has a dog."),
            ("Were you married?", "Yes, I am.", "Rowan was married."),
            (
                "Were you married?",
                "No, I'm not.",
                "Rowan was not married.",
            ),
            ("Were you married?", "네, 있어요.", "Rowan was married."),
            (
                "Is your sister married?",
                "No, I am not.",
                "Rowan's sister is not married.",
            ),
            (
                "강아지 있으셨어요?",
                "네, 있어요.",
                "주인은 강아지가 있었다.",
            ),
            (
                "강아지 있으셨어요?",
                "아니요, 없어요.",
                "주인은 강아지가 없었다.",
            ),
            ("담배 피우세요?", "Yes, I did.", "주인은 담배를 피운다."),
            (
                "Do you have a dog?",
                "No. Yes.",
                "Rowan does not have a dog.",
            ),
            (
                "Do you have a dog?",
                "No, yeah.",
                "Rowan does not have a dog.",
            ),
            (
                "강아지 키우세요?",
                "아니요.",
                "주인은 강아지도 키우지 않는다.",
            ),
        ] {
            if stated_words(text, own, reply).is_some_and(|words| words != own) {
                wrong.push(format!("not refused: {reply} / {own} / {text}"));
            }
        }
        // A bare no is never an acknowledgement, so it keeps only its own words.
        for (reply, text) in [
            ("Do you have a dog?", "Rowan has a dog."),
            ("Do you drive to work?", "Rowan does not work."),
            ("Shall I book the class?", "Rowan does not want the class."),
            ("Do you only eat meat?", "Rowan does not eat meat."),
            ("Do you only have a dog?", "Rowan does not have a dog."),
            (
                "Do you like all vegetables?",
                "Rowan does not like vegetables.",
            ),
            (
                "Do you live in Paris and work from home?",
                "Rowan does not live in Paris and does not work from home.",
            ),
            (
                "Do you have any objection to the deposit?",
                "Rowan does not have any objection to the deposit.",
            ),
        ] {
            if stated_words(text, "No.", reply).as_deref() != Some("No.") {
                wrong.push(format!("not refused: {reply} / No. / {text}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
