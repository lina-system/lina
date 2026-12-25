mod answers;
mod senses;

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

pub(crate) use answers::stated_words;

use crate::store::{StoreError, Transaction};

static DIRECTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?imx)
        (?:^|[.!?]\s+)(?:please\s+)?(?:
            (?:from\s+now\s+on,?\s+)?(?:always|never)\s+[a-z]+\b
            |(?:you|the\s+(?:next\s+|future\s+)?agent)\s+(?:must|shall)\s+\w+
        )
        |(?:^|[.!?]\s+)[^.!?\n]*(?:하라|해라|[아어여해]\s*줘|하세요|하십시오|지\s*마(?:라|세요)|[아어]\s*라)(?:[.!?]|\s*$)
        |(?:^|[.!?]\s+)(?:항상|앞으로)\s+[^.!?\n]+해(?:[.!?]|\s*$)
    ").unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(?:today|tomorrow|yesterday
            |(?:next|last|this)\s+(?:day|week|month|year|(?:mon|tues|wednes|thurs|fri|satur|sun)day)
            |in\s+\d+\s+(?:days?|weeks?|months?|years?))\b
        |(?:^|[^가-힣])(?:오늘|내일|어제|모레|(?:이번|다음|지난)\s*(?:주|달|해)
            |\d+\s*(?:일|주|개월|년)\s*(?:뒤|후|전))
            (?:은|는|이|가|에|의|로|부터|까지|$|[^가-힣])
    ",
    )
    .unwrap()
});

const MATCH: &str = "SELECT line_id FROM memory.lines
    WHERE page_slug = $1
        AND state IN ('current', 'contested')
        AND memory.fold(text) = memory.fold($2)
        AND ($3::text IS NULL
             OR (subject_key IS NOT NULL
                 AND memory.fold(subject_key) = memory.fold($3)
                 AND at >= $4::text::date))
    ORDER BY line_id LIMIT 1";

const ACK_PHRASES: &[&str] = &[
    "ack",
    "acknowledged",
    "agreed",
    "all right",
    "alright",
    "appreciate it",
    "cool",
    "fine",
    "good",
    "got it",
    "gotcha",
    "great",
    "i see",
    "k",
    "makes sense",
    "nice",
    "noted",
    "ok",
    "okay",
    "right",
    "roger",
    "sounds good",
    "sure",
    "thank you",
    "thanks",
    "thx",
    "ty",
    "understood",
    "will do",
    "yeah",
    "yep",
    "yes",
    "yup",
    "ㅇㅋ",
    "감사합니다",
    "감사해요",
    "고마워",
    "고마워요",
    "그래",
    "그래요",
    "네",
    "알겠습니다",
    "알겠어요",
    "알았어",
    "알았어요",
    "예",
    "오케이",
    "응",
    "좋아",
    "좋아요",
    "확인",
    "확인했습니다",
    "확인했어요",
];

// Neutral grammar and third-person framing words that never carry a distinct fact from context.
// Keep words describing tastes, obligations, prices, or actions (favorite, hobby, approve, email, book) out.
const STOPWORDS: &[&str] = &[
    "about", "accepted", "after", "agent", "agreed", "all", "also", "an", "and", "answered", "any",
    "are", "as", "at", "be", "been", "before", "being", "both", "but", "by", "can", "chose",
    "chosen", "could", "did", "do", "does", "each", "every", "for", "from", "had", "has", "have",
    "he", "her", "here", "him", "his", "if", "in", "instead", "into", "is", "it", "its", "just",
    "may", "me", "might", "mine", "more", "most", "must", "my", "no", "not", "of", "ok", "okay",
    "on", "only", "or", "other", "our", "over", "owner", "person", "replied", "said", "same",
    "shall", "she", "should", "so", "some", "stated", "still", "such", "than", "that", "the",
    "their", "them", "then", "there", "they", "this", "to", "too", "under", "us", "user", "very",
    "want", "wanted", "wants", "was", "we", "were", "what", "when", "where", "which", "while",
    "who", "will", "with", "would", "yes", "you", "your",
];

const KOREAN_ENDINGS: &[&str] = &[
    "이라고",
    "입니다",
    "이에요",
    "했어요",
    "습니다",
    "예요",
    "했다",
    "한다",
    "해요",
    "하다",
    "에서",
    "에게",
    "으로",
    "부터",
    "까지",
    "라고",
    "다고",
    "이다",
];

const KOREAN_PARTICLES: &[&str] = &[
    "은", "는", "이", "가", "을", "를", "에", "의", "도", "만", "와", "과", "로",
];

fn is_bare_acknowledgement(words: &str) -> bool {
    let parts: Vec<String> = words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    if parts.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < parts.len() {
        let two = (i + 1 < parts.len())
            .then(|| format!("{} {}", parts[i], parts[i + 1]))
            .filter(|pair| ACK_PHRASES.binary_search(&pair.as_str()).is_ok());
        if two.is_some() {
            i += 2;
        } else if ACK_PHRASES.binary_search(&parts[i].as_str()).is_ok() {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

pub(crate) fn borrowed_from_context(text: &str, own_words: &[&str], context: &[&str]) -> bool {
    let context_tokens: Vec<String> = context.iter().flat_map(|s| content_tokens(s)).collect();
    if context_tokens.is_empty() {
        return false;
    }
    let own: Vec<String> = own_words
        .iter()
        .flat_map(|own| own_tokens(text, own))
        .collect();
    borrowed(text, &context_tokens, &own)
}

/// The words of `own_words`, and those of `text` that paraphrase them.
fn own_tokens(text: &str, own_words: &str) -> Vec<String> {
    let mut own = content_tokens(own_words);
    own.extend(paraphrase_tokens(text, own_words));
    own
}

fn paraphrase_tokens(text: &str, own_words: &str) -> Vec<String> {
    senses::paraphrased(text, own_words)
        .into_iter()
        .flat_map(content_tokens)
        .collect()
}

/// True when a word of `text` is in `context` and not in `own`.
fn borrowed(text: &str, context: &[String], own: &[String]) -> bool {
    content_tokens(text).iter().any(|token| {
        context.iter().any(|c| same_word(token, c)) && !own.iter().any(|o| same_word(token, o))
    })
}

/// Checks a candidate against earlier agent replies while allowing tokens that only resolve an
/// explicit answer (open wh-question wording or a numbered option selected by reference).
pub(crate) fn borrowed_from_replies(text: &str, messages: &[(&str, &str)]) -> bool {
    let context_tokens: Vec<String> = messages
        .iter()
        .flat_map(|(_, reply)| content_tokens(reply))
        .collect();
    if context_tokens.is_empty() {
        return false;
    }
    let mut allowed: Vec<String> = messages
        .iter()
        .flat_map(|(own, _)| own_tokens(text, own))
        .collect();
    for (own, reply) in messages {
        if !reply.is_empty() {
            allowed.extend(referent_tokens(reply, own));
        }
    }
    borrowed(text, &context_tokens, &allowed)
}

fn referent_tokens(reply: &str, own_words: &str) -> Vec<String> {
    static WH_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:what|where|when|who|whom|whose|which|how)\b|^(?:무슨|어떤|어디|언제|누구|몇|왜)").unwrap()
    });
    static OPTION_MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(?:option|choice)\s*[1-4]\b").unwrap());
    let mut tokens = Vec::new();
    for chunk in reply.split_inclusive(['.', '!', '?', '\n']) {
        let Some(sentence) = chunk.strip_suffix('?') else {
            continue;
        };
        let trimmed = sentence.trim();
        if WH_QUESTION.is_match(trimmed) {
            let head = trimmed
                .split_once(':')
                .map_or(trimmed, |(prefix, _)| prefix);
            if !OPTION_MARKER.is_match(head) {
                tokens.extend(content_tokens(head));
            }
        }
    }
    if let Some(selected) = selected_option_text(reply, own_words) {
        tokens.extend(content_tokens(&selected));
    }
    tokens
}

fn selected_option_index(own_words: &str) -> Option<usize> {
    static SELECTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:the\s+)?(?:(first|1st)|(second|2nd)|(third|3rd)|(fourth|4th))\s+(?:option|one|choice)\b|\b(?:option|choice)\s*(?:(1|one)|(2|two)|(3|three)|(4|four))\b|(?:(첫\s*번째|1\s*번)|(두\s*번째|2\s*번)|(세\s*번째|3\s*번)|(네\s*번째|4\s*번))",
        )
        .unwrap()
    });
    let caps = SELECTED.captures(own_words)?;
    (0..4).find(|&idx| {
        caps.get(idx + 1).is_some() || caps.get(idx + 5).is_some() || caps.get(idx + 9).is_some()
    })
}

fn selected_option_text(reply: &str, own_words: &str) -> Option<String> {
    let idx = selected_option_index(own_words)?;
    let options = extract_options(reply);
    options
        .into_iter()
        .find_map(|(n, text)| (n == idx + 1).then_some(text))
}

fn extract_options(reply: &str) -> Vec<(usize, String)> {
    static LABELED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(?:option|choice)\s*([1-4])\s*([:.(-])?").unwrap());
    static NUMBERED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*([1-4])[.)]\s+([^\n]+)").unwrap());
    let matches: Vec<_> = LABELED.captures_iter(reply).collect();
    if matches.len() >= 2 {
        let mut out = Vec::new();
        for (i, caps) in matches.iter().enumerate() {
            let Some(num) = caps.get(1).and_then(|m| m.as_str().parse::<usize>().ok()) else {
                continue;
            };
            let full = caps.get(0).unwrap();
            let delim = caps.get(2).map(|m| m.as_str());
            let end = matches
                .get(i + 1)
                .map_or(reply.len(), |next| next.get(0).unwrap().start());
            let slice = &reply[full.end()..end];
            let body = if delim == Some("(") {
                slice.split_once(')').map_or(slice, |(inside, _)| inside)
            } else {
                slice
                    .split(['\n', '.', '?', ';', '('])
                    .next()
                    .unwrap_or(slice)
            };
            let body = body.trim().trim_end_matches([',', ' ']);
            let body = body
                .strip_suffix(" or")
                .or_else(|| body.strip_suffix(" and"))
                .unwrap_or(body)
                .trim();
            if !body.is_empty() {
                out.push((num, body.to_owned()));
            }
        }
        return out;
    }
    let numbered: Vec<(usize, String)> = NUMBERED
        .captures_iter(reply)
        .filter_map(|caps| {
            let num = caps.get(1)?.as_str().parse::<usize>().ok()?;
            let raw = caps.get(2)?.as_str();
            let body = raw.split(['.', '?', ';', '(']).next().unwrap_or(raw).trim();
            (!body.is_empty()).then(|| (num, body.to_owned()))
        })
        .collect();
    if numbered.len() >= 2 {
        numbered
    } else {
        Vec::new()
    }
}

/// Why the person's `own_words` do not state `text`, if they do not. `replies` are the agent's texts before those words, and
/// the first is the one they answer. `earlier` is what the person said before in the same turn, each with the card's
/// question it answers or an empty text: it is theirs too, while only `own_words` can be a bare yes to a reply.
pub(crate) fn ground(
    text: &str,
    own_words: &str,
    outside: &[&str],
    replies: &[&str],
    earlier: &[(&str, &str)],
) -> Option<Value> {
    let answered = replies.first().copied().unwrap_or_default();
    let Some(own_words) = stated_words(text, own_words, answered) else {
        return Some(json!({
            "status": "refused",
            "reason": "acknowledgement",
            "error": "Nothing was written: a bare acknowledgement states no fact of the person's. A yes to your direct question about a plain fact of the person's life keeps that whole question as a statement, in its own words and tense, and nothing more. To keep any other fact, ask them to say it in their own words. Do not tell them that it was remembered."
        }));
    };
    let own: Vec<&str> = std::iter::once(&*own_words)
        .chain(earlier.iter().map(|e| e.0))
        .collect();
    if borrowed_from_context(text, &own, outside) {
        return Some(json!({
            "status": "refused",
            "reason": "forwarded",
            "error": "Nothing was written: that detail appears only in forwarded or pasted text, a file or a page, not in the person's own words."
        }));
    }
    let mut replies: Vec<(&str, &str)> = replies.iter().map(|r| (&*own_words, *r)).collect();
    replies.extend(earlier);
    if borrowed_from_replies(text, &replies) {
        return Some(json!({
            "status": "refused",
            "reason": "suggestion",
            "error": "Nothing was written: that detail comes only from the agent's earlier message, not from what the person stated or agreed to."
        }));
    }
    None
}

fn content_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .filter_map(|raw| {
            let lower = raw.to_lowercase();
            let has_digit = lower.bytes().any(|b| b.is_ascii_digit());
            if !has_digit && lower.is_ascii() && lower.len() == 1 {
                return None;
            }
            if !has_digit && KOREAN_PARTICLES.contains(&lower.as_str()) {
                return None;
            }
            let normalized = strip_korean_particle(&lower).to_owned();
            if normalized.is_empty() || STOPWORDS.binary_search(&normalized.as_str()).is_ok() {
                return None;
            }
            Some(normalized)
        })
        .collect()
}

fn strip_korean_particle(token: &str) -> &str {
    for ending in KOREAN_ENDINGS {
        if let Some(stem) = token.strip_suffix(ending)
            && stem.chars().count() >= 2
        {
            return stem;
        }
    }
    for particle in KOREAN_PARTICLES {
        if let Some(stem) = token.strip_suffix(particle)
            && stem.chars().count() >= 1
            && stem.chars().all(is_hangul)
        {
            return stem;
        }
    }
    token
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{ac00}'..='\u{d7a3}')
}

fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if !a.is_ascii()
        || !b.is_ascii()
        || a.bytes().any(|b| b.is_ascii_digit())
        || b.bytes().any(|b| b.is_ascii_digit())
    {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() < 3 {
        return false;
    }
    matches!(
        long.strip_prefix(short),
        Some("s" | "es" | "d" | "ed" | "ing" | "er" | "ers" | "ly")
    ) || short
        .strip_suffix('e')
        .is_some_and(|stem| matches!(long.strip_prefix(stem), Some("ed" | "ing" | "er" | "ers")))
}

pub(crate) fn screen(text: &str) -> Option<Value> {
    if DIRECTIVE.is_match(text) {
        Some(
            json!({"status":"refused", "reason":"instruction", "error":"A memory cannot direct a future agent."}),
        )
    } else if RELATIVE.is_match(text) {
        Some(
            json!({"status":"held", "reason":"relative_time", "error":"Rewrite the time as an absolute date before saving."}),
        )
    } else {
        None
    }
}

pub(crate) fn duplicate(line: i64) -> Value {
    json!({"status":"held", "reason":"duplicate", "known":true, "kept":format!("line:{line}")})
}

pub(crate) async fn review(
    tx: &Transaction<'_>,
    page: &str,
    date: &str,
    text: &str,
    source: &str,
    subject_key: Option<&str>,
) -> Result<Option<Value>, StoreError> {
    if let Some(row) = tx
        .query_opt(MATCH, &[&page, &text, &subject_key, &date])
        .await?
    {
        return Ok(Some(duplicate(row.get(0))));
    }
    Ok(derived(text, source).then(|| json!({"status":"held", "reason":"derived", "error":"Keep the stated facts instead of a calculated result."})))
}

fn derived(text: &str, source: &str) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+(?:,[0-9]{3})*").unwrap());
    static EXPRESSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d\s*[-+*/]\s*\d+\s*=").unwrap());
    let values = |s: &str| {
        NUMBER
            .find_iter(s)
            .filter_map(|n| n.as_str().replace(',', "").parse::<i64>().ok())
            .collect::<Vec<_>>()
    };
    if EXPRESSION.is_match(text) {
        return true;
    }
    let output = values(text);
    let [result] = output.as_slice() else {
        return false;
    };
    let input = values(source);
    input.len() >= 2
        && !input.contains(result)
        && input.into_iter().try_fold(0_i64, i64::checked_add) == Some(*result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_keeps_stated_facts_and_absolute_dates() {
        for fact in [
            "The person always cycles to work.",
            "The meeting is on 2031-05-08.",
            "회의는 2031년 5월 8일이다.",
            "항상 자전거로 출근한다.",
        ] {
            assert_eq!(screen(fact), None);
        }
        assert!(!derived("The total was 42.", "The total was 42."));
    }

    #[test]
    fn grounding_excludes_forwarded_details_bare_acks_and_unagreed_suggestion_details() {
        assert!(ACK_PHRASES.windows(2).all(|w| w[0] < w[1]));
        assert!(STOPWORDS.windows(2).all(|w| w[0] < w[1]));

        assert!(is_bare_acknowledgement("Okay, thanks."));
        assert!(is_bare_acknowledgement("Got it!"));
        assert!(is_bare_acknowledgement("네, 알겠어요."));
        assert!(!is_bare_acknowledgement(""));
        assert!(!is_bare_acknowledgement(
            "Thanks, I am off to the dentist at noon."
        ));
        assert!(!is_bare_acknowledgement("No, Sunday afternoon instead."));

        let fwd = ["Ann's cat is named Biscuit."];
        assert_eq!(
            ground(
                "Ann's cat is named Biscuit.",
                "I like Ann's cat.",
                &fwd,
                &[],
                &[]
            )
            .and_then(|v| v["reason"].as_str().map(str::to_owned)),
            Some("forwarded".to_owned())
        );
        assert_eq!(
            ground(
                "Rowan likes Ann's cat Biscuit.",
                "I like Ann's cat.",
                &fwd,
                &[],
                &[]
            )
            .and_then(|v| v["reason"].as_str().map(str::to_owned)),
            Some("forwarded".to_owned())
        );
        assert_eq!(
            ground(
                "Rowan likes Ann's cat.",
                "I like Ann's cat.",
                &fwd,
                &[],
                &[]
            ),
            None
        );
        assert_eq!(
            ground(
                "앤의 고양이 이름은 비스킷이다.",
                "앤의 고양이를 좋아해요.",
                &["앤의 고양이 이름은 비스킷이다."],
                &[],
                &[],
            )
            .and_then(|v| v["reason"].as_str().map(str::to_owned)),
            Some("forwarded".to_owned())
        );
        assert_eq!(
            ground(
                "주인은 앤의 고양이를 좋아한다.",
                "앤의 고양이를 좋아해요.",
                &["앤의 고양이 이름은 비스킷이다."],
                &[],
                &[],
            ),
            None
        );

        let suggestion = "I suggest the Saturday morning pottery wheel class at Clayworks for $85 \
with a non-refundable deposit. Shall I email the studio and note that pottery is your favorite hobby?";
        let partial = "Saturday morning at Clayworks works, for a single session only.";
        assert_eq!(
            ground(
                "Rowan chose Saturday morning at Clayworks.",
                partial,
                &[],
                &[suggestion],
                &[]
            ),
            None
        );
        assert_eq!(
            ground(
                "Rowan wants a single session only.",
                partial,
                &[],
                &[suggestion],
                &[]
            ),
            None
        );
        for unagreed in [
            "Rowan agreed to the $85 non-refundable deposit.",
            "Pottery is Rowan's favorite hobby.",
            "Rowan approved emailing the studio.",
        ] {
            assert_eq!(
                ground(unagreed, partial, &[], &[suggestion], &[])
                    .and_then(|v| v["reason"].as_str().map(str::to_owned)),
                Some("suggestion".to_owned()),
                "{unagreed}"
            );
        }
        assert_eq!(
            ground(
                "Rowan chose Saturday morning at Clayworks.",
                "Okay, thanks.",
                &[],
                &[suggestion],
                &[]
            )
            .and_then(|v| v["reason"].as_str().map(str::to_owned)),
            Some("acknowledgement".to_owned())
        );
        let correction = "No, Sunday afternoon instead, not Saturday morning.";
        assert_eq!(
            ground(
                "Rowan wants Sunday afternoon instead of Saturday morning.",
                correction,
                &[],
                &[suggestion],
                &[]
            ),
            None
        );
        for unagreed in [
            "Rowan wants Sunday afternoon at Clayworks for $85.",
            "Pottery is Rowan's lasting favorite hobby.",
            "Rowan approved emailing the studio for Sunday afternoon.",
        ] {
            assert_eq!(
                ground(unagreed, correction, &[], &[suggestion], &[])
                    .and_then(|v| v["reason"].as_str().map(str::to_owned)),
                Some("suggestion".to_owned()),
                "{unagreed}"
            );
        }

        // Question-answer referent resolution keeps standalone answers while still rejecting trailing offers.
        let qa_reply = "What city do you live in? Shall I email the studio and note that pottery is your favorite hobby?";
        assert_eq!(
            ground(
                "The person lives in Paris.",
                "Paris.",
                &[],
                &[qa_reply],
                &[]
            ),
            None
        );
        for unagreed in [
            "The person approved emailing the studio.",
            "Pottery is the person's favorite hobby.",
        ] {
            assert_eq!(
                ground(unagreed, "Paris.", &[], &[qa_reply], &[])
                    .and_then(|v| v["reason"].as_str().map(str::to_owned)),
                Some("suggestion".to_owned()),
                "{unagreed}"
            );
        }

        // Explicit option selection resolves only the chosen option, keeping unselected options and extras out.
        let options_reply = "Which works better: Option 1 (Saturday morning at Clayworks) or Option 2 (Sunday afternoon at Kiln House)? \
Shall I email the studio for the $85 non-refundable deposit and note pottery as your favorite hobby?";
        let picked = "The first option, for a single session only.";
        assert_eq!(
            ground(
                "The person chose Saturday morning at Clayworks.",
                picked,
                &[],
                &[options_reply],
                &[],
            ),
            None
        );
        assert_eq!(
            ground(
                "The person wants a single session only.",
                picked,
                &[],
                &[options_reply],
                &[],
            ),
            None
        );
        for unagreed in [
            "The person chose Sunday afternoon at Kiln House.",
            "The person agreed to the $85 non-refundable deposit.",
            "Pottery is the person's favorite hobby.",
            "The person approved emailing the studio.",
        ] {
            assert_eq!(
                ground(unagreed, picked, &[], &[options_reply], &[])
                    .and_then(|v| v["reason"].as_str().map(str::to_owned)),
                Some("suggestion".to_owned()),
                "{unagreed}"
            );
        }
    }
    #[test]
    fn a_paraphrase_changes_no_tense_denial_or_meaning() {
        let mut taken = Vec::new();
        for (text, own, outside) in [
            (
                "주인은 파리에 살아요.",
                "저는 파리에 살지 않아요.",
                "저는 리옹에 살아요.",
            ),
            (
                "주인은 파리에 살아요.",
                "저는 파리에 살았어요.",
                "저는 리옹에 살아요.",
            ),
            (
                "주인은 노트북을 샀다.",
                "노트북을 구매하지 않았어요.",
                "앤은 카메라를 샀다.",
            ),
            (
                "주인은 노트북을 샀다.",
                "노트북을 구매하고 싶어요.",
                "앤은 카메라를 샀다.",
            ),
            (
                "The person bought a car.",
                "I didn't buy a car.",
                "Ann bought a boat.",
            ),
            (
                "The person bought a car.",
                "I want to buy a car.",
                "Ann bought a boat.",
            ),
            (
                "The person lives in Paris.",
                "I lived in Paris.",
                "Ann lives in Lyon.",
            ),
            (
                "The person moved to Paris.",
                "I am moving to Paris.",
                "Ann moved to Lyon.",
            ),
            (
                "The person lives in Paris.",
                "No, I lived in Paris years ago.",
                "Do you live in Paris?",
            ),
            (
                "주인은 파리에 거주한다.",
                "저는 파리에서 와인을 삽니다.",
                "앤은 리옹에 거주해요.",
            ),
            (
                "The person resides in Paris.",
                "I have a Paris poster in my living room.",
                "Ann resides in Lyon.",
            ),
            (
                "The person works in Paris.",
                "I employed a nanny in Paris.",
                "Ann works in Lyon.",
            ),
            (
                "The person finished Dune.",
                "I own the complete Dune set.",
                "Ann finished Emma.",
            ),
            (
                "주인은 마라톤을 완료했다.",
                "마라톤 영화 끝내줬어요.",
                "앤은 마라톤을 완료했다.",
            ),
            (
                "The person relocated to Paris.",
                "The film about Paris was moving.",
                "Ann relocated to Lyon.",
            ),
            (
                "주인은 자전거를 고쳤다.",
                "수리남에서 자전거를 봤어요.",
                "앤은 시계를 고쳤다.",
            ),
            (
                "The person rents a flat in Paris.",
                "I lease my flat in Paris to students.",
                "Ann rents a flat in Lyon.",
            ),
            (
                "The person's mother is a physician.",
                "My mother is a doctor of law.",
                "Ann is a physician.",
            ),
            (
                "The person collects movies.",
                "I collect camera film.",
                "Ann collects movies.",
            ),
            (
                "The person's brother has a large house.",
                "My big brother has a house.",
                "Ann has a large house.",
            ),
            (
                "The person started a bakery.",
                "I am thinking of beginning a bakery.",
                "Ann started a school.",
            ),
            (
                "The person assisted Mira.",
                "I will not help Mira.",
                "Ann assisted Rowan.",
            ),
            (
                "The person detests olives.",
                "I hated olives as a child.",
                "Ann detests beets.",
            ),
            (
                "The person has children.",
                "I have a kid.",
                "Ann has children.",
            ),
            (
                "The person purchased a car.",
                "If I bought a car, I would drive.",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a car.",
                "Mira told me I bought a car.",
                "Ann purchased a boat.",
            ),
            (
                "주인은 노트북을 구매했다.",
                "민수가 노트북을 샀어요.",
                "앤은 카메라를 구매했다.",
            ),
            (
                "주인은 노트북을 구매했다.",
                "노트북을 안 샀어요.",
                "앤은 카메라를 구매했다.",
            ),
            (
                "주인은 2020년부터 서울에서 근무했다.",
                "저는 2020년까지 서울에서 일했어요.",
                "앤은 리옹에서 근무했다.",
            ),
            (
                "The person resides in block C.",
                "I live in block B.",
                "Ann resides in Lyon.",
            ),
            (
                "The person purchased a car from Mira.",
                "I bought a car for Mira.",
                "Ann purchased a boat.",
            ),
            (
                "주인은 세종에 산다.",
                "저는 세종로에 거주해요.",
                "앤은 리옹에 산다.",
            ),
            (
                "The person completed Dune.",
                "I finished all but Dune.",
                "Ann completed Emma.",
            ),
            (
                "The person purchased a car after 2020.",
                "I bought a car before 2020.",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a lamp for $9.",
                "I bought a lamp for $9.50.",
                "Ann purchased a boat.",
            ),
            (
                "The person relocated to Paris from Lyon.",
                "I moved to Lyon from Paris.",
                "Ann relocated to Rome.",
            ),
            (
                "The person recently purchased a car.",
                "I bought a car in 1995.",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a car.",
                "We bought a car.",
                "Ann purchased a boat.",
            ),
            (
                "The person lives in Paris.",
                "I reside in Rome but work in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person resides in Paris.",
                "I live in a village near Paris.",
                "Ann resides in Lyon.",
            ),
            (
                "주인은 파리에 거주한다.",
                "저는 파리 빵 덕분에 살아요.",
                "앤은 리옹에 거주한다.",
            ),
            (
                "주인은 서울에서 근무한다.",
                "다음 달부터 서울에서 일해요.",
                "앤은 리옹에서 근무한다.",
            ),
            (
                "주인은 노트북을 구매했다.",
                "민수 노트북을 샀어요.",
                "앤은 카메라를 구매했다.",
            ),
            (
                "주인은 파리에 살아요.",
                "저는 파리에 살아 보고 싶어요.",
                "저는 리옹에 살아요.",
            ),
            (
                "주인은 파리에 거주한다.",
                "저는 파리에 살아 봤어요.",
                "앤은 리옹에 거주한다.",
            ),
            (
                "주인은 파리에서 근무한다.",
                "파리에서 일해 봤어요.",
                "앤은 리옹에서 근무한다.",
            ),
            (
                "주인은 파리에 거주한다.",
                "제가 파리에 산다 치고 계산해 주세요.",
                "앤은 리옹에 거주한다.",
            ),
            (
                "주인은 파리에 거주한다.",
                "저는 파리 와인을 만 원에 삽니다.",
                "앤은 리옹에 거주한다.",
            ),
            (
                "주인은 파리에 거주한다.",
                "저는 파리 빵 맛에 살아요.",
                "앤은 리옹에 거주한다.",
            ),
            (
                "주인은 노트북을 구매했다.",
                "민수도 노트북을 샀어요.",
                "앤은 카메라를 구매했다.",
            ),
            (
                "The person does not live in Paris.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person never bought a car.",
                "I purchased a car.",
                "Ann bought a boat.",
            ),
            (
                "주인은 노트북을 안 샀다.",
                "노트북을 구매했어요.",
                "앤은 카메라를 샀다.",
            ),
            (
                "The person used to live in Paris.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person will live in Paris.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person's sister lives in Paris.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "주인의 동생은 파리에 살아요.",
                "저는 파리에 거주해요.",
                "저는 리옹에 살아요.",
            ),
            (
                "The person detests olives.",
                "I hate to admit it, but I love olives.",
                "Ann detests beets.",
            ),
            (
                "The person relocated to Paris.",
                "I moved the meeting to Paris.",
                "Ann relocated to Lyon.",
            ),
            (
                "The person assisted Mira.",
                "I helped myself to Mira's cake.",
                "Ann assisted Rowan.",
            ),
            (
                "The person resides in Paris.",
                "I live nowhere near Paris.",
                "Ann resides in Lyon.",
            ),
            (
                "The person purchased a car.",
                "I bought neither car.",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a car.",
                "I bought a car. Just kidding!",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a car.",
                "Mira wrote \"Hello. I bought a car. Bye.\"",
                "Ann purchased a boat.",
            ),
            (
                "The person purchased a car.",
                "Mira's message:\nI bought a car.",
                "Ann purchased a boat.",
            ),
            (
                "The person resides in Paris.",
                "Ann thinks I live in Paris.",
                "Tom resides in Lyon.",
            ),
            (
                "The person lives in Paris.",
                "I reside in Rome. I visited Paris.",
                "I live in Lyon.",
            ),
        ] {
            if !borrowed_from_context(text, &[own], &[outside])
                || !borrowed_from_replies(text, &[(own, outside)])
            {
                taken.push(format!("{text} / {own}"));
            }
        }
        for (text, own, reply) in [
            (
                "The person agreed to the lease.",
                "900 euros.",
                "How much is the rent? Shall I prepare the lease?",
            ),
            (
                "The person approved the repair.",
                "The sink.",
                "What needs fixing? Shall I book the repair?",
            ),
        ] {
            if !borrowed_from_replies(text, &[(own, reply)]) {
                taken.push(format!("{text} / {own}"));
            }
        }
        assert!(taken.is_empty(), "{taken:#?}");
    }
    #[test]
    fn a_paraphrase_of_the_persons_words_is_theirs_and_an_outside_detail_is_not() {
        for (text, own, outside) in [
            (
                "The person lives in Paris.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person resides in Paris.",
                "I live in Paris.",
                "Ann resides in Lyon.",
            ),
            (
                "The person bought a car.",
                "I purchased a car.",
                "Ann bought a boat.",
            ),
            (
                "주인은 파리에 살아요.",
                "저는 파리에 거주해요.",
                "저는 리옹에 살아요.",
            ),
            (
                "주인은 노트북을 구매했다.",
                "노트북을 샀어요.",
                "앤은 카메라를 구매했다.",
            ),
            (
                "The person relocated to Paris.",
                "I just moved to Paris.",
                "Ann relocated to Lyon.",
            ),
            (
                "주인은 파리에 산다.",
                "저는 파리에 거주해요.",
                "앤은 리옹에 산다.",
            ),
            (
                "주인은 파리에서 근무한다.",
                "파리에서 일해요.",
                "앤은 리옹에서 근무한다.",
            ),
            (
                "주인은 제주도에 살아요.",
                "저는 제주도에 거주해요.",
                "저는 리옹에 살아요.",
            ),
            (
                "주인은 종로에 산다.",
                "종로에 거주합니다.",
                "앤은 리옹에 산다.",
            ),
            (
                "주인은 집에서 근무한다.",
                "저는 집에서 일해요.",
                "앤은 리옹에서 근무한다.",
            ),
            (
                "The person bought a lamp for $9.50.",
                "I purchased a lamp for $9.50.",
                "Ann bought a boat.",
            ),
        ] {
            assert!(!borrowed_from_context(text, &[own], &[outside]), "{text}");
            assert!(!borrowed_from_replies(text, &[(own, outside)]), "{text}");
        }
        for (text, own, outside) in [
            // The outside detail itself, next to a paraphrased verb.
            (
                "The person lives in Lyon.",
                "I reside in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person bought a boat.",
                "I purchased a car.",
                "Ann bought a boat.",
            ),
            (
                "주인은 리옹에 살아요.",
                "저는 파리에 거주해요.",
                "저는 리옹에 살아요.",
            ),
            // A different claim in the same place of the sentence.
            (
                "The person lives in Paris.",
                "I work in Paris.",
                "I live in Lyon.",
            ),
            (
                "The person loves pottery.",
                "I hate pottery.",
                "Ann loves jazz.",
            ),
            (
                "The person loves pottery.",
                "I like pottery.",
                "Ann loves jazz.",
            ),
            (
                "The person adopted a dog.",
                "I adopted a cat.",
                "Ann has a dog.",
            ),
            (
                "주인은 파리에 살아요.",
                "저는 파리에서 근무해요.",
                "저는 리옹에 살아요.",
            ),
        ] {
            assert!(
                borrowed_from_context(text, &[own], &[outside]),
                "{text} / {own}"
            );
            assert!(
                borrowed_from_replies(text, &[(own, outside)]),
                "{text} / {own}"
            );
        }
    }
}
