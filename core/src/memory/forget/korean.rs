//! Korean wording of a forget request. The verb closes a Korean sentence, so a command counts only when a
//! known imperative ends the message. A negated, reported or asked form ends differently and is no request.
//! A Korean sentence hides its subject, so `일정을 삭제해 주세요` can also tell what someone does for the person. A command
//! therefore deletes only a reference or the message just before it. Words that describe a memory make the core ask.

use std::sync::LazyLock;

use regex::Regex;

use super::TargetRef;

const NOT_KEPT: &str = r"(?:(?:기억|저장|기록|보관)\s*하|남기)지\s*(?:마(?:요|세요|십시오|라)?|말아(?:\s*(?:줘요?|주세요|주십시오)|요|라)?)";
static NOT_KEPT_LAST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?:^|\s){NOT_KEPT}$")).unwrap());
static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &r"(?x)^(?:제발\s+)?(?P<object>.+?)\s+(?:좀\s+)?(?:
            (?:(?:잊어|지워)(?:\s*버려)?|(?:삭제|제거)\s*해|없애)
                (?:\s*(?:줘요?|주세요|주십시오|주라)|라)?
            |(?:잊으|지우|없애|(?:삭제|제거)\s*하)(?:세요|십시오)
            |(?:삭제|제거)\s*부탁\s*(?:해요?|드려요|드립니다)
            |(?P<not_kept>${not_kept})
        )$"
        .replace("${not_kept}", NOT_KEPT),
    )
    .unwrap()
});
static HISTORY: LazyLock<Regex> = LazyLock::new(|| {
    let history =
        r"(?:그\s+)?(?:(?:모든|전체)\s+)?(?:(?:변경|수정)\s+)?(?:이력|히스토리|기록|버전)";
    Regex::new(&format!(
        r"(?:(?:와|과|랑|하고|\s및|\s그리고)\s+{history}(?:을|를|까지|도)?|\s{history}(?:까지|도|\s*포함해서))(?:\s+(?:모두|전부|다))?$"
    ))
    .unwrap()
});
static PREVIOUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:
            [이그](?:거|것|걸|건)
            |(?:(?:내|제)가\s+)?방금\s+(?:(?:내|제)가\s+)?
                (?:(?:말한|말씀드린)\s*(?:거|것|걸|건|내용)|한\s+(?:말|얘기|이야기)|보낸\s+(?:거|것|걸|건|메시지))
            |(?:이|그|(?:내\s+)?(?:마지막|바로\s+전))\s+메시지
        )(?:을|를|은|는)?$",
    )
    .unwrap()
});

/// Whether the sentence ends in "do not remember it", with or without an object.
pub(in crate::memory) fn is_not_kept(sentence: &str) -> bool {
    NOT_KEPT_LAST.is_match(sentence)
}

/// What a sentence says before "do not remember it".
pub(in crate::memory) fn before_not_kept(sentence: &str) -> &str {
    NOT_KEPT_LAST
        .find(sentence)
        .map_or(sentence, |found| &sentence[..found.start()])
}

pub(super) struct Command<'a> {
    pub(super) object: &'a str,
    /// "Do not remember it" rather than "forget it".
    pub(super) not_kept: bool,
}

/// What the message asks to forget, or `None` when it does not end in a command.
pub(super) fn command(text: &str) -> Option<Command<'_>> {
    let found = COMMAND.captures(text)?;
    Some(Command {
        object: found.name("object")?.as_str(),
        not_kept: found.name("not_kept").is_some(),
    })
}

/// Whether a command with references means exactly these: nothing but joining words between them, so that
/// `line:12는 기억, line:13은 지워줘` (keep the first, delete the second) deletes neither.
pub(super) fn names_only_references(text: &str) -> bool {
    let Some(command) = command(text) else {
        return false;
    };
    let object = HISTORY.replace(command.object, "");
    let words: Vec<&str> = object
        .split_whitespace()
        .map(|word| {
            word.trim_end_matches(',')
                .trim_start_matches(['"', '\'', '`', '(', '[', '{'])
        })
        .collect();
    let is_reference = |word: &&str| TargetRef::parse(designated(word)).is_ok();
    let (Some(first), Some(last)) = (
        words.iter().position(is_reference),
        words.iter().rposition(is_reference),
    ) else {
        return false;
    };
    words[..first]
        .iter()
        .all(|word| matches!(*word, "이제" | "기억에서" | "메모리에서"))
        && words[first..=last]
            .iter()
            .all(|word| is_reference(word) || matches!(*word, "및" | "그리고"))
        && words[last + 1..].iter().all(|word| {
            matches!(
                *word,
                "기억"
                    | "기억을"
                    | "내용"
                    | "내용을"
                    | "이제"
                    | "기억에서"
                    | "메모리에서"
                    | "모두"
                    | "전부"
                    | "다"
            )
        })
}

pub(super) fn asks_history(object: &str) -> bool {
    HISTORY.is_match(object)
}

pub(super) fn is_previous_message(object: &str) -> bool {
    PREVIOUS.is_match(object)
}

/// The reference inside a word that may carry quotes and a particle, as in `` `page:notes`를 ``.
pub(super) fn designated(word: &str) -> &str {
    let closers = ['"', '\'', '`', ')', ']', '}'];
    let bare = ["이랑", "하고", "와", "과", "랑", "도", "만"]
        .iter()
        .find_map(|particle| {
            word.strip_suffix(particle)
                .filter(|stem| !stem.ends_with(is_syllable))
        })
        .unwrap_or_else(|| without_object_particle(word));
    bare.trim_end_matches(closers)
}

/// Drops 을/를/는 only where it fits the syllable before it, so `마을` and `page:가을` stay whole. 은 also ends names
/// (`page:김정은`), so it stays after any Korean syllable.
/// After a digit, a Latin letter or a closing quote the sound is unknown and either form fits.
fn without_object_particle(word: &str) -> &str {
    let mut chars = word.chars();
    let particle = chars.next_back();
    let stem = chars.as_str();
    let fits = stem.chars().next_back().is_some_and(|last| match particle {
        Some('은') => !is_syllable(last),
        Some('을') => !is_syllable(last) || closed(last),
        Some('를' | '는') => !is_syllable(last) || !closed(last),
        _ => false,
    });
    if fits { stem } else { word }
}

fn is_syllable(c: char) -> bool {
    matches!(c, '가'..='힣')
}

/// Whether a syllable ends in a consonant.
fn closed(syllable: char) -> bool {
    is_syllable(syllable) && !(syllable as u32 - '가' as u32).is_multiple_of(28)
}

/// Whether a particle fits behind `stem`: one for a last syllable that ends in a consonant, or one for the others. A word in
/// other letters takes both.
pub(in crate::memory) fn fits(stem: &str, after_consonant: bool) -> bool {
    stem.chars()
        .next_back()
        .is_some_and(|last| !is_syllable(last) || closed(last) == after_consonant)
}

/// Whether a word carries a particle that gives it a part in the sentence: "번호는", "안내에만".
pub(in crate::memory) fn has_particle(word: &str) -> bool {
    let mut chars = word.chars();
    match chars.next_back() {
        Some('은' | '을' | '이' | '과') => fits(chars.as_str(), true),
        Some('는' | '를' | '가' | '와') => fits(chars.as_str(), false),
        Some('도' | '만' | '로' | '에') => !chars.as_str().is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closing_imperative_is_a_command() {
        for (text, wanted) in [
            ("line:12 잊어줘", "line:12"),
            ("파란 난초를 좀 삭제해 주세요", "파란 난초를"),
            ("방금 말한 거 기억하지 마", "방금 말한 거"),
            ("이거 저장하지 말아 주세요", "이거"),
            ("line:12 지워 버려", "line:12"),
        ] {
            assert_eq!(command(text).map(|c| c.object), Some(wanted), "{text}");
        }
        for text in [
            "line:12 잊지 마",
            "line:12 지우지 말아 줘",
            "line:12 삭제하지 마세요",
            "line:12 지워 달라고 했어",
            "line:12 언제 지웠어",
            "\"line:12 잊어줘\"",
            "잊어줘",
        ] {
            assert!(command(text).is_none(), "{text}");
        }
    }

    #[test]
    fn particles_are_dropped_only_where_they_fit() {
        assert_eq!(designated("line:12를"), "line:12");
        assert_eq!(designated("`page:notes`와"), "`page:notes");
        assert_eq!(designated("page:회의록을"), "page:회의록");
        assert_eq!(designated("page:가을"), "page:가을");
        assert_eq!(designated("page:김정은"), "page:김정은");
        assert!(asks_history("page:notes와 모든 이력"));
        assert!(asks_history("page:notes 이력까지"));
        assert!(!asks_history("page:notes 이력"));
    }

    #[test]
    fn only_references_and_joining_words_name_what_to_forget() {
        for text in [
            "line:12 잊어줘",
            "line:12와 line:13을 지워줘",
            "line:12, line:13 모두 지워줘",
            "line:12 그리고 line:13 삭제해 주세요",
            "이제 line:12 내용을 지워줘",
            "page:notes와 모든 이력을 지워줘",
        ] {
            assert!(names_only_references(text), "{text}");
        }
        for text in [
            "line:12는 기억, line:13은 지워줘",
            "line:12 기억 line:13 지워줘",
            "line:12만 기억, line:13은 삭제해 주세요",
            "line:12는 다 기억 line:13 지워줘",
            "line:12 안 지워 주세요",
            "line:12 말고 line:13 지워줘",
            "할머니가 line:12 지워 주세요",
            "파란 난초를 잊어줘",
        ] {
            assert!(!names_only_references(text), "{text}");
        }
    }
}
