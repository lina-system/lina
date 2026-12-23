//! Korean wording of a forget request. The verb closes a Korean sentence, so a command counts only when a
//! known imperative ends the message. A negated, reported or asked form ends differently and is no request.
//! Some endings also close a plain statement (`비서는 매일 일정을 삭제해 줘요`, the secretary deletes the schedule for me).
//! Next to words that describe a memory those never delete, nor does any ending next to a word that may be the subject:
//! the person is asked.

use std::sync::LazyLock;

use regex::Regex;

use super::TargetRef;

const NOT_KEPT: &str = r"(?:(?:기억|저장|기록|보관)\s*하|남기)지\s*(?:마(?:요|세요|십시오|라)?|말아(?:\s*(?:줘요?|주세요|주십시오)|요|라)?)";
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
static MAY_STATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)(?:
            (?:지워(?:\s*버려)?|(?:삭제|제거)\s*해|없애)\s*줘요?
            |잊어|지워|버려|(?:삭제|제거)\s*해|없애
            |(?:잊으|지우|없애|(?:삭제|제거)\s*하)세요
            |부탁\s*(?:해요?|드려요|드립니다)
            |남기지\s*\S+(?:\s*\S+)?
        )$",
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
    static ENDING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?:^|\s){NOT_KEPT}$")).unwrap());
    ENDING.is_match(sentence)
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

/// Whether the ending also closes a statement: `얼룩을 지워줘요` (it removes stains), `음식 남기지 마` (leave no food).
pub(super) fn may_state(text: &str) -> bool {
    MAY_STATE.is_match(text)
}

/// Whether a word may carry a particle other than that of an object, or a condition. Such a word can be the subject of a
/// statement (`할머니가 얼룩을 지워 주세요`, grandmother removes the stains for me), and its form alone does not tell it from a
/// noun like `고양이` or `포도`. `고양이를` names the object without doubt.
pub(super) fn may_have_subject(object: &str) -> bool {
    object.split_whitespace().any(|word| {
        word.chars().nth(1).is_some()
            && word.ends_with([
                '이', '가', '서', '은', '는', '도', '만', '와', '과', '랑', '고', '의', '면',
            ])
    })
}

/// Whether the command names what it means without room for another reading.
pub(super) fn is_clear(text: &str, explicit: bool) -> bool {
    let Some(found) = COMMAND.captures(text) else {
        return false;
    };
    let object = found.name("object").unwrap().as_str();
    if explicit {
        return HISTORY.replace(object, "").split_whitespace().all(|word| {
            let word = word
                .trim_end_matches(',')
                .trim_start_matches(['"', '\'', '`', '(', '[', '{']);
            matches!(
                word,
                "기억"
                    | "기억을"
                    | "내용"
                    | "내용을"
                    | "이제"
                    | "기억에서"
                    | "메모리에서"
                    | "및"
                    | "그리고"
                    | "모두"
                    | "전부"
                    | "다"
            ) || TargetRef::parse(designated(word)).is_ok()
        });
    }
    if is_previous_message(object) {
        return true;
    }
    !object.contains([
        ':', ',', '.', '!', '"', '\'', '`', '“', '”', '‘', '’', '「', '」',
    ]) && !object.ends_with([" 안", " 못"])
        && !object.split_whitespace().any(|word| {
            matches!(
                word,
                "말고" | "빼고" | "제외하고" | "대신" | "또는" | "혹은" | "그리고"
            ) || word.ends_with("거나")
        })
}

pub(super) fn asks_history(object: &str) -> bool {
    HISTORY.is_match(object)
}

pub(super) fn asks_source_or_page(object: &str) -> bool {
    ["메시지", "출처", "대화", "첨부", "페이지", "파일", "문서"]
        .iter()
        .any(|word| object.contains(word))
}

pub(super) fn is_previous_message(object: &str) -> bool {
    PREVIOUS.is_match(object)
}

/// The words, as written, that must all appear in the one remembered line the request means.
pub(super) fn terms(object: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut words = object.split_whitespace().peekable();
    while let Some(word) = words.next() {
        let about = words
            .peek()
            .is_some_and(|next| matches!(*next, "대한" | "대해" | "관한"));
        let word = if about {
            word.strip_suffix('에').unwrap_or(word)
        } else {
            word
        };
        if !matches!(
            bare_term(word),
            "내" | "제"
                | "나의"
                | "저의"
                | "대한"
                | "대해"
                | "관한"
                | "관련"
                | "기억"
                | "기억에서"
                | "메모리에서"
                | "사실"
                | "내용"
                | "것"
                | "거"
                | "이제"
                | "모두"
                | "전부"
                | "다"
        ) {
            terms.push(word.to_owned());
        }
    }
    terms
}

/// Whether `word` of a remembered line is `term`, bare or with a particle. A single syllable never takes a
/// particle here: `포도` (grape) must not match `포` (jerky).
fn same_word(word: &str, term: &str) -> bool {
    let Some(particle) = word.strip_prefix(term) else {
        return false;
    };
    let Some(last) = term.chars().next_back() else {
        return false;
    };
    match particle {
        "" => true,
        _ if is_syllable(last) && term.chars().count() == 1 => false,
        "을" | "은" | "이" | "과" => !is_syllable(last) || closed(last),
        "를" | "는" | "가" | "와" => !is_syllable(last) || !closed(last),
        "의" | "에" | "에서" | "에게" => true,
        _ => false,
    }
}

/// Whether `word` of a remembered line could be the requested `term`. Any ending counts, since a second line that may
/// be meant only makes the core ask. A compound counts too (`흰국화` for `국화`), except for a single syllable.
pub(super) fn may_mean(word: &str, term: &str) -> bool {
    let term = bare_term(term);
    word.starts_with(term) || term.chars().nth(1).is_some() && word.contains(term)
}

/// Whether `word` can only be the requested `term`. `이`, `가`, `은` and `과` also end nouns, so `고양` (a city) does
/// not surely mean `고양이` (a cat), nor `김정은` (a name) the word `김정`. `는` also ends verbs: `자라` (a turtle), `자라는` (growing).
pub(super) fn surely_means(word: &str, term: &str) -> bool {
    [term, without_object_particle(term)].iter().any(|term| {
        same_word(word, term)
            && (!term.ends_with(is_syllable)
                || !matches!(&word[term.len()..], "이" | "가" | "은" | "는" | "과"))
    })
}

fn bare_term(term: &str) -> &str {
    term.strip_suffix('은')
        .filter(|stem| stem.ends_with(closed))
        .unwrap_or_else(|| without_object_particle(term))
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
    fn an_ending_that_closes_a_statement_is_told_from_a_request() {
        for text in [
            "얼룩을 지워줘요",
            "벌레 없애 줘",
            "일정을 삭제해 줘",
            "약속을 잊어버려",
            "비밀번호를 잊으세요",
            "비서에게 일정 삭제 부탁해요",
            "음식 남기지 마",
            "음식 남기지 말아 주세요",
        ] {
            assert!(command(text).is_some() && may_state(text), "{text}");
        }
        for text in [
            "난초를 잊어줘",
            "난초를 잊어버려 줘",
            "난초를 삭제해 주세요",
            "난초를 지워라",
            "난초를 삭제하십시오",
            "난초를 기억하지 마세요",
            "난초를 저장하지 말아 줘",
        ] {
            assert!(command(text).is_some() && !may_state(text), "{text}");
        }
    }

    #[test]
    fn a_word_that_may_be_the_subject_is_told_from_an_object() {
        for object in [
            "할머니가 얼룩을",
            "어머니께서 벌레를",
            "튤립도",
            "이사하면 주소를",
        ] {
            assert!(may_have_subject(object), "{object}");
        }
        for object in ["파란 난초를", "고양이를", "휴가 계획을", "튤립"] {
            assert!(!may_have_subject(object), "{object}");
        }
    }

    #[test]
    fn particles_are_dropped_only_where_they_fit() {
        assert_eq!(designated("line:12를"), "line:12");
        assert_eq!(designated("`page:notes`와"), "`page:notes");
        assert_eq!(designated("page:회의록을"), "page:회의록");
        assert_eq!(designated("page:가을"), "page:가을");
        assert!(same_word("난초를", "난초"));
        assert!(same_word("고양이를", "고양이"));
        assert!(!same_word("포도", "포"));
        assert!(!same_word("난초밭", "난초"));
        assert!(same_word("lina를", "lina"));
        assert!(may_mean("LINA", "LINA를") && surely_means("LINA", "LINA를"));
        assert!(may_mean("고양이", "고양") && !surely_means("고양이", "고양"));
        assert!(may_mean("김정의", "김정은") && !surely_means("김정의", "김정은"));
        assert!(surely_means("김정은", "김정은"));
        assert!(may_mean("국화다", "국화를") && !surely_means("국화다", "국화를"));
        assert!(!surely_means("자라는", "자라"));
        assert_eq!(designated("page:김정은"), "page:김정은");
        assert_eq!(terms("파란 난초에 대한 기억"), ["파란", "난초"]);
        assert!(asks_history("page:notes와 모든 이력"));
        assert!(asks_history("page:notes 이력까지"));
        assert!(!asks_history("page:notes 이력"));
    }
}
