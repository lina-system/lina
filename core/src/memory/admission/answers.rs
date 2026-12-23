//! What a message with no detail of its own states: nothing when it acknowledges the reply before
//! it, and the asked fact when it answers that reply's one direct yes/no question about the person.
//!
//! Only recognised question forms count. Offers, proposals, requests for consent and the agent's
//! own readings ("You like it, right?") fall through to an acknowledgement, because a missed fact
//! can be asked again while an invented agreement stays on the page.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::{content_tokens, is_bare_acknowledgement, is_hangul, same_word};

static YES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:yes|yeah|yep|yup|네|예|응)\b\W*
        (?:(?:i|we)\s+(?:do|did|am|was|are|were|have|had)\b|(?:있어요?|있습니다|맞아요?|맞습니다)(?:\W|$))?
        (?P<rest>.*)$",
    )
    .unwrap()
});
static NO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:no|nope|nah|아니|아니요|아니오|아뇨)\b\W*
        (?:(?:(?:i|we)\s+(?:do|did|was|are|were|have|had)(?:\s+not|n['’]t)|i(?:['’]m|\s+am)\s+not)\b
            |(?:없어요?|없습니다|아니에요|아닙니다)(?:\W|$))?
        (?P<rest>.*)$",
    )
    .unwrap()
});

static ENGLISH_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:(?:and|also|by\s+the\s+way|btw|just\s+curious|out\s+of\s+curiosity|quick\s+question)[,:]?\s+)*
        (?:(?:do|did|are|were|have|had)\s+you|(?:do|does|did|is|are|was|were|has|have|had)\s+your)\s",
    )
    .unwrap()
});
// Wording that makes the question an offer, a proposal, a request for consent, a check of the
// agent's reading, or a choice, or that points outside the question for its meaning.
static ENGLISH_NOT_FACTUAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)\b(?:i|me|my|we|(?-i:us)|our|let['’]s|(?-i:it)|this|that|these|those|or
        |want|wish|need|prefer|mind|fancy|care|feel|like\s+to|agree\w*|accept\w*|approv\w*|confirm\w*
        |consent\w*|authori[sz]\w*|commit\w*|promise\w*|mean\w*|think\w*|thought|believe|suppose
        |consider\w*|know|understand|reali[sz]e|interest(?:ed)?|ok|okay|fine|happy|glad|sure|ready|free
        |available|willing|comfortable|keen|on\s+board|(?:open|up|down)\s+(?:for|to)|good\s+with
        |saying|asking|suggesting|looking|hoping|planning|going
        |have\s+(?:(?:any|some|a|the)\s+)?(?:time|moment|minute))\b",
    )
    .unwrap()
});

// The endings of a Korean question that asks for a fact. Offers (할까요, 하실래요) and readings
// (하시죠, 하시는군요, 하시네요) end otherwise, so they never match.
static KOREAN_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)(?:하|했|이)?(?:
            으?(?:세요|시나요|신가요|십니까|셨(?:나요|어요?|습니까))
            |(?:았|었|였)(?:나요|어요?|습니까)
            |[은는]?가요|인가요|한가요|합니까|입니까|습니까|나요|어요|아요|예요|에요|있어
        )$",
    )
    .unwrap()
});
static KOREAN_NOT_FACTUAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)무엇|뭐|뭘|무슨|어디|언제|누구|누가|몇|어떤|어떻|어때|어떠|왜|얼마|어느
        |겠|드릴|드려|주세|주실|주시|줄까|괜찮|원하|싶|필요|되[나세었]|될|됐|동의|승인|허락|확인|관심|시간
        |좋(?:으|을|나|아요?$)|맞|말씀|뜻|건가|거[예야]|것|이대로|그대로|그렇|이렇|그러|이러|제가|저희|저는|우리
        |이거|그거|저거|이건|그건|이걸|그걸|아니면|또는|혹은|생각|예정|계획|알고|아시|아세|이해",
    )
    .unwrap()
});
static KOREAN_LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:(?:혹시|그런데|근데|그리고|참|아)[,\s]+)+").unwrap());

static NEGATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)\b(?:no|not|never|none|nor|neither|without|cannot)\b|n['’]t\b
        |없|않|아니|아닌|아닙|모르|몰[라랐]|(?:^|\s)(?:안|못)\s|못[하한해했]",
    )
    .unwrap()
});

// `content_tokens` drops these as framing, but they turn "has a dog" into another claim.
static STANCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:wants?|wanted|agreed|accepted|chose|chosen|should|must|shall|may|might|could|would|will)\b",
    )
    .unwrap()
});

static CONTRACTED_NOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b\w+n['’]t\b").unwrap());
// Korean words for the person, and the auxiliaries of 키우고 있다, 없다 and 키우지 않는다.
static KOREAN_NEUTRAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:사람|주인|사용자|본인|안|못|(?:있|없|않|아니|아닌|아닙|한|했|하지|하고).*)$")
        .unwrap()
});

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
    let affirmed = bare_answer(own_words)?;
    let question = factual_question(reply)?;
    (affirmed != NEGATIVE.is_match(text) && restates(text, question)).then_some(question)
}

fn bare_answer(own_words: &str) -> Option<bool> {
    let own_words = own_words.trim();
    [(&YES, true), (&NO, false)]
        .into_iter()
        .find_map(|(pattern, affirmed)| {
            let rest = pattern.captures(own_words)?.name("rest")?.as_str();
            (!rest.contains(char::is_alphanumeric) || is_bare_acknowledgement(rest))
                .then_some(affirmed)
        })
}

/// The reply's closing question, when it is the only one asked and it asks for a fact. After two
/// questions, or a remark that follows the question, nobody can tell what a bare yes is for.
fn factual_question(reply: &str) -> Option<&str> {
    let is_mark = |c: char| matches!(c, '?' | '？');
    let asked = reply
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !is_mark(c))
        .strip_suffix(is_mark)?
        .trim_end_matches(is_mark);
    if asked.contains(is_mark) {
        return None;
    }
    let question = asked
        .rsplit(['.', '!', '\n', '。', '！', '…'])
        .next()?
        .trim_matches([' ', '*', '_']);
    if NEGATIVE.is_match(question) {
        return None;
    }
    let factual = if question.contains(is_hangul) {
        KOREAN_QUESTION.is_match(question) && !KOREAN_NOT_FACTUAL.is_match(question)
    } else {
        ENGLISH_QUESTION.is_match(question) && !ENGLISH_NOT_FACTUAL.is_match(question)
    };
    factual.then_some(question)
}

/// A bare answer states the whole question and nothing more. "No" to "Do you drive to work?" does not
/// say that the person has no work, "yes" to "a dog allergy" names no dog, and a "dog named Rex" says
/// more than "a dog". Only the opening word, which names the person, may be new.
fn restates(text: &str, question: &str) -> bool {
    let mut asked = content_tokens(&KOREAN_LEAD.replace(question, ""));
    // A Korean question closes on its conjugated verb, which a statement conjugates differently.
    let verb = asked
        .pop_if(|last| KOREAN_QUESTION.is_match(last))
        .map(|last| KOREAN_QUESTION.replace(&last, "").into_owned())
        .filter(|stem| !matches!(stem.as_str(), "" | "있" | "계"));
    if (verb.is_none() && asked.is_empty()) || STANCE.is_match(text) {
        return false;
    }
    let is_verb = |word: &str| {
        verb.as_deref()
            .is_some_and(|stem| opens_with_stem(word, stem))
    };
    let text = CONTRACTED_NOT.replace_all(text.trim(), "not");
    let (opening, rest) = text.split_once(' ').unwrap_or((&text, ""));
    let (opening, rest) = (content_tokens(opening), content_tokens(rest));
    let mut said = opening.iter().chain(&rest);
    asked
        .iter()
        .all(|a| said.clone().any(|word| same_word(a, word)))
        && (verb.is_none() || said.any(|word| is_verb(word)))
        && rest.iter().all(|word| {
            KOREAN_NEUTRAL.is_match(word)
                || is_verb(word)
                || asked.iter().any(|a| same_word(a, word))
        })
}

/// Compares syllables without their final consonant, which Korean endings change (사세요, 산다).
fn opens_with_stem(token: &str, stem: &str) -> bool {
    let open = |c: char| {
        if is_hangul(c) {
            (u32::from(c) - 0xac00) / 28
        } else {
            u32::from(c)
        }
    };
    let mut token = token.chars().map(open);
    stem.chars().map(open).all(|c| token.next() == Some(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_answer_states_the_one_fact_it_was_asked_and_nothing_else() {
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
        ] {
            assert!(
                stated_words(text, own, reply).is_some_and(|words| words != own),
                "{reply} / {own} / {text}"
            );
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
        ] {
            assert_eq!(
                stated_words(text, own, reply),
                None,
                "{reply} / {own} / {text}"
            );
        }
        // A bare no is never an acknowledgement, so it keeps only its own words.
        for (reply, text) in [
            ("Do you have a dog?", "Rowan has a dog."),
            ("Do you drive to work?", "Rowan does not work."),
            ("Shall I book the class?", "Rowan does not want the class."),
        ] {
            assert_eq!(
                stated_words(text, "No.", reply).as_deref(),
                Some("No."),
                "{text}"
            );
        }
    }
}
