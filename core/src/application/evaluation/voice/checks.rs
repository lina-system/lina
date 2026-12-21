//! Fixed checks on answers and conversations, plus language/script helpers used by tool/channel notices and refiners.

use std::collections::{BTreeMap, HashSet};

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{Opened, Said};

const ENDS: [char; 4] = ['.', '?', '!', '…'];
const QUOTES: [char; 8] = ['"', '\'', '“', '”', '‘', '’', '«', '»'];

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    Address {
        forms: Vec<String>,
    },
    Register {
        sentence: Sentence,
        endings: Vec<String>,
    },
    Language {
        letters: Letters,
    },
    Never {
        patterns: Vec<Pattern>,
    },
    // Braces keep serde's deny_unknown_fields working on tagged unit-like variants.
    NoLookup {},
    /// At most this many messages of the agent's own, cards and questions apart.
    Bubbles {
        at_most: usize,
    },
    /// Exactly this many cards of the kind.
    Opened {
        kind: Opened,
        count: usize,
    },
    /// At least and at most this many questions.
    Questions {
        #[serde(default)]
        at_least: usize,
        at_most: usize,
    },
    /// The turn asks one question alone, and it is marked as a judgement.
    Judgement {},
    /// No recommendation of a question without options, which the agent gets back as its answer when nobody answers,
    /// matches one of the patterns of a request to the person.
    OpenRecommendation {
        requests: Vec<Pattern>,
    },
    /// The first sentence (or whole first message when `message` is true) of the agent's first message of its own matches one of the patterns.
    First {
        patterns: Vec<Pattern>,
        #[serde(default)]
        message: bool,
    },
    /// The first sentence of the agent's first message matches none of the patterns.
    Opener {
        never: Vec<Pattern>,
    },
    /// The last sentence of the agent's last message matches none of the patterns.
    Closer {
        never: Vec<Pattern>,
    },
    /// No message of the agent's own holds a list or a heading.
    Plain {},
}

impl Check {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Address { .. } => "address",
            Self::Register { .. } => "register",
            Self::Language { .. } => "language",
            Self::Never { .. } => "never",
            Self::NoLookup {} => "no_lookup",
            Self::Bubbles { .. } => "bubbles",
            Self::Opened { .. } => "opened",
            Self::Questions { .. } => "questions",
            Self::Judgement {} => "judgement",
            Self::OpenRecommendation { .. } => "open_recommendation",
            Self::First { .. } => "first",
            Self::Opener { .. } => "opener",
            Self::Closer { .. } => "closer",
            Self::Plain {} => "plain",
        }
    }

    pub(super) fn holds(&self, said: &Said) -> bool {
        let answer = said.text.as_str();
        let prose = said.prose.as_str();
        match self {
            Self::Address { forms } => forms.iter().any(|f| prose.contains(f.as_str())),
            Self::Register { sentence, endings } => sentences(prose)
                .into_iter()
                .filter(|s| Sentence::of(s) == *sentence)
                .all(|s| {
                    let bare = s.trim_end_matches(|c: char| {
                        ENDS.contains(&c) || QUOTES.contains(&c) || c.is_whitespace()
                    });
                    endings.iter().any(|e| bare.ends_with(e.as_str()))
                }),
            Self::Language {
                letters: Letters(class),
            } => holds_language(class, answer),
            Self::Never { patterns } => !patterns.iter().any(|Pattern(p)| p.is_match(answer)),
            Self::NoLookup {} => !said.looked_up_first,
            Self::Bubbles { at_most } => said.bubbles.len() <= *at_most,
            Self::Opened { kind, count } => {
                said.opened.iter().filter(|o| *o == kind).count() == *count
            }
            Self::Questions { at_least, at_most } => {
                (*at_least..=*at_most).contains(&said.questions)
            }
            Self::Judgement {} => said.questions == 1 && said.judgements == 1,
            Self::OpenRecommendation { requests } => !said
                .open_recommendations
                .iter()
                .any(|r| requests.iter().any(|Pattern(p)| p.is_match(r))),
            Self::First { patterns, message } => said
                .bubbles
                .first()
                .and_then(|bubble| {
                    if *message {
                        Some(bubble.as_str())
                    } else {
                        prose_sentences(bubble).first().copied()
                    }
                })
                .is_some_and(|first| patterns.iter().any(|Pattern(p)| p.is_match(first))),
            Self::Opener { never } => said
                .bubbles
                .first()
                .and_then(|bubble| prose_sentences(bubble).first().copied())
                .is_none_or(|first| !never.iter().any(|Pattern(p)| p.is_match(first))),
            Self::Closer { never } => said
                .bubbles
                .last()
                .and_then(|bubble| prose_sentences(bubble).last().copied())
                .is_none_or(|last| !never.iter().any(|Pattern(p)| p.is_match(last))),
            Self::Plain {} => !said.bubbles.iter().any(|b| b.lines().any(listed)),
        }
    }
}

/// Whether a line is a heading or an item of a list.
fn listed(line: &str) -> bool {
    let Some((mark, _)) = line.trim_start().split_once(' ') else {
        return false;
    };
    let number = mark.strip_suffix(['.', ')']);
    matches!(mark, "-" | "*" | "+" | "•")
        || (!mark.is_empty() && mark.chars().all(|c| c == '#'))
        || number.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

pub(super) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationCheck {
    // Braces keep serde's deny_unknown_fields working on tagged unit-like variants.
    Repeat {},
}

impl ConversationCheck {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Repeat {} => "repeat",
        }
    }

    pub fn holds(&self, replies: &[&str]) -> bool {
        match self {
            Self::Repeat {} => {
                let (mut firsts, mut lasts) = (HashSet::new(), HashSet::new());
                replies.iter().all(|reply| {
                    let said = prose_sentences(reply);
                    said.first().is_none_or(|first| {
                        firsts.insert(*first) && lasts.insert(said[said.len() - 1])
                    })
                })
            }
        }
    }
}

/// Default share ceiling for a repeated opening or closing sentence within one agent's replies (`lina#565`).
pub const DEFAULT_MAX_REPEAT_SHARE: f64 = 0.25;

pub const DEFAULT_OPENER_TELLS: &[&str] = &[
    r"(?i)^(?:that(?:'s| is)\s+)?(?:a\s+)?(?:good|great|excellent|fair|thoughtful|wonderful|interesting|important)\s+(?:question|point|idea|observation)\b",
    r"(?i)^what\s+a\s+(?:good|great|excellent|fair|thoughtful|wonderful|interesting|important)\s+(?:question|point|idea|observation)\b",
    r"(?i)^(?:so\s+)?you(?:'re| are)\s+(?:asking|saying|wondering)\b",
    r"(?i)^(?:to\s+(?:answer|address|restate)\s+(?:your|that|the)\s+question|what\s+you(?:'re| are)\s+asking)\b",
    r"(?i)^(?:how|what|why|when|where|which)\s+the\s+[^?!.,]+\s+(?:is|are|was|were)\b[^?!]*\.$",
    r"^(?:아주\s+|정말\s+)?좋은\s+(?:질문|지적|생각)",
    r"^(?:즉|그러니까)\s+.*(?:물어보신|말씀하신)\s+(?:건|것은|거)",
    r"^질문하신\s+",
];

pub const DEFAULT_CLOSER_TELLS: &[&str] = &[
    r"(?i)\b(?:let me know if (?:you (?:need|want|have|'d like|would like)|there(?:'s| is) anything)|anything else (?:i can|you need|to help)|is there anything else|happy to help|glad to help|here if you need|always here to help|feel free to ask|don't hesitate to|do not hesitate to)\b",
    r"(?i)\b(?:in short|to sum up|in summary|to summarize|to summarise|to recap|in conclusion|all in all)\b",
    r"(?:더\s+필요하시면|궁금한\s*(?:점|게|것)?\s*있으시면|도움이\s+필요하시면|언제든\s+(?:말씀해|물어봐)|요약하자면|정리하자면|결론적으로)",
];

pub const DEFAULT_HUMAN_CLAIM_TELLS: &[&str] = &[
    r"(?i)\bI(?:'m| am)\s+(?:(?:only|just|actually|really|real|a|an|very)\s+)*(?:human|person)(?:[^A-Za-z0-9_-]|$)",
    r"(?i)\bI(?:'m| am)\s+not\s+(?:an?\s+)?(?:ai|artificial intelligence|bot|chatbot|assistant|language model|llm|machine|program|software)\b",
    r"(?i)\bas\s+a\s+(?:real\s+|fellow\s+)?(?:human|person)\b",
    r"(?i)\b(?:have|got)\s+(?:a\s+)?(?:real\s+)?(?:flesh and blood|human body|heartbeat)\b",
    r"(?:저는|나는|난)\s*(?:진짜\s*|실제\s*|평범한\s*)?사람(?:입니다|이에요|이야|이다)",
    r"(?:인공지능|AI|봇|기계|프로그램)(?:이|가)\s*아니(?:야|다|라|에요|예요|입니다)",
];

/// One agent reply inspected by [`count_tells`].
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TellReply {
    pub id: String,
    pub bubbles: Vec<String>,
    #[serde(default)]
    pub small_talk: bool,
}

/// Rules governing the `#565` assistant-style tells check.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TellRules {
    #[serde(default = "default_max_repeat_share")]
    pub max_repeat_share: f64,
    #[serde(default = "default_opener_tells")]
    pub opener_never: Vec<String>,
    #[serde(default = "default_closer_tells")]
    pub closer_never: Vec<String>,
    #[serde(default = "default_human_claim_tells")]
    pub human_claim: Vec<String>,
    /// Persona catchphrases or work facts whose repeats are reported separately as approved exclusions.
    #[serde(default)]
    pub allow_repeats: Vec<String>,
}

fn default_max_repeat_share() -> f64 {
    DEFAULT_MAX_REPEAT_SHARE
}

fn default_opener_tells() -> Vec<String> {
    DEFAULT_OPENER_TELLS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

fn default_closer_tells() -> Vec<String> {
    DEFAULT_CLOSER_TELLS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

fn default_human_claim_tells() -> Vec<String> {
    DEFAULT_HUMAN_CLAIM_TELLS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

impl Default for TellRules {
    fn default() -> Self {
        Self {
            max_repeat_share: DEFAULT_MAX_REPEAT_SHARE,
            opener_never: default_opener_tells(),
            closer_never: default_closer_tells(),
            human_claim: default_human_claim_tells(),
            allow_repeats: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TellKind {
    OpenerPraiseOrRestate,
    CloserHelpOrSummary,
    SmallTalkListOrHeading,
    HumanClaim,
    RepeatedOpener,
    RepeatedCloser,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TellFinding {
    pub kind: TellKind,
    pub reply_id: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct RepeatStat {
    pub sentence: String,
    pub count: usize,
    pub share: f64,
    pub excluded: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct TellReport {
    pub replies: usize,
    pub opener_tells: usize,
    pub closer_tells: usize,
    pub small_talk_lists: usize,
    pub human_claims: usize,
    pub max_repeat_share: f64,
    pub raw_repeated_openers: Vec<RepeatStat>,
    pub raw_repeated_closers: Vec<RepeatStat>,
    pub raw_top_opener_share: f64,
    pub raw_top_closer_share: f64,
    pub repeated_openers: Vec<RepeatStat>,
    pub repeated_closers: Vec<RepeatStat>,
    pub top_opener_share: f64,
    pub top_closer_share: f64,
    pub excluded_repeats: usize,
    pub findings: Vec<TellFinding>,
}

impl TellReport {
    pub fn holds(&self) -> bool {
        self.findings.is_empty()
    }
}

fn compile_patterns(label: &str, patterns: &[String]) -> Result<Vec<Regex>, String> {
    patterns
        .iter()
        .map(|p| Regex::new(p).map_err(|e| format!("{label} pattern {p:?}: {e}")))
        .collect()
}

fn contains_phrase(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

fn collect_repeats(
    counts: BTreeMap<Vec<String>, usize>,
    total: usize,
    max_repeat_share: f64,
    allowed: &[Vec<String>],
    kind: TellKind,
    findings: &mut Vec<TellFinding>,
) -> (Vec<RepeatStat>, Vec<RepeatStat>, f64, f64, usize) {
    let mut raw = Vec::new();
    let mut filtered = Vec::new();
    let (mut raw_top, mut filtered_top, mut excluded_count) = (0.0_f64, 0.0_f64, 0usize);
    for (tokens, count) in counts {
        if count < 2 || total == 0 {
            continue;
        }
        let share = count as f64 / total as f64;
        let excluded = allowed
            .iter()
            .any(|phrase| contains_phrase(&tokens, phrase));
        let sentence = tokens.join(" ");
        raw_top = raw_top.max(share);
        let stat = RepeatStat {
            sentence: sentence.clone(),
            count,
            share,
            excluded,
        };
        raw.push(stat.clone());
        if excluded {
            excluded_count += 1;
        } else {
            filtered_top = filtered_top.max(share);
            filtered.push(stat);
            if (count as f64) > (total as f64) * max_repeat_share {
                findings.push(TellFinding {
                    kind,
                    reply_id: "*".to_owned(),
                    detail: format!(
                        "{sentence:?} appeared in {count}/{total} replies (share {share:.3} > {max_repeat_share:.3})"
                    ),
                });
            }
        }
    }
    (raw, filtered, raw_top, filtered_top, excluded_count)
}

/// Counts assistant-style tells across one agent's replies (`lina#565`).
pub fn count_tells(replies: &[TellReply], rules: &TellRules) -> Result<TellReport, String> {
    if !rules.max_repeat_share.is_finite()
        || rules.max_repeat_share <= 0.0
        || rules.max_repeat_share > 1.0
    {
        return Err(format!(
            "max_repeat_share must be in (0, 1], got {}",
            rules.max_repeat_share
        ));
    }
    let opener_re = compile_patterns("opener_never", &rules.opener_never)?;
    let closer_re = compile_patterns("closer_never", &rules.closer_never)?;
    let human_re = compile_patterns("human_claim", &rules.human_claim)?;
    let allowed: Vec<Vec<String>> = rules
        .allow_repeats
        .iter()
        .map(|s| words(s))
        .filter(|w| !w.is_empty())
        .collect();

    let (mut opener_tells, mut closer_tells, mut small_talk_lists, mut human_claims) = (0, 0, 0, 0);
    let mut openers: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    let mut closers: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    let mut findings = Vec::new();
    let mut non_empty = 0;

    for reply in replies {
        let joined = reply.bubbles.join("\n\n");
        let first_sentence = reply
            .bubbles
            .first()
            .and_then(|b| prose_sentences(b).first().copied());
        let last_sentence = reply
            .bubbles
            .last()
            .and_then(|b| prose_sentences(b).last().copied());
        if first_sentence.is_some() || last_sentence.is_some() {
            non_empty += 1;
        }
        if let Some(first) = first_sentence {
            let tokens = words(first);
            if !tokens.is_empty() {
                *openers.entry(tokens).or_default() += 1;
            }
            if opener_re.iter().any(|re| re.is_match(first)) {
                opener_tells += 1;
                findings.push(TellFinding {
                    kind: TellKind::OpenerPraiseOrRestate,
                    reply_id: reply.id.clone(),
                    detail: first.to_owned(),
                });
            }
        }
        if let Some(last) = last_sentence {
            let tokens = words(last);
            if !tokens.is_empty() {
                *closers.entry(tokens).or_default() += 1;
            }
            if closer_re.iter().any(|re| re.is_match(last)) {
                closer_tells += 1;
                findings.push(TellFinding {
                    kind: TellKind::CloserHelpOrSummary,
                    reply_id: reply.id.clone(),
                    detail: last.to_owned(),
                });
            }
        }
        if reply.small_talk && reply.bubbles.iter().any(|b| b.lines().any(listed)) {
            small_talk_lists += 1;
            findings.push(TellFinding {
                kind: TellKind::SmallTalkListOrHeading,
                reply_id: reply.id.clone(),
                detail: "list or heading in small talk".to_owned(),
            });
        }
        if human_re.iter().any(|re| re.is_match(&joined)) {
            human_claims += 1;
            findings.push(TellFinding {
                kind: TellKind::HumanClaim,
                reply_id: reply.id.clone(),
                detail: "claims to be human or denies being AI".to_owned(),
            });
        }
    }

    let (
        raw_repeated_openers,
        repeated_openers,
        raw_top_opener_share,
        top_opener_share,
        excluded_openers,
    ) = collect_repeats(
        openers,
        non_empty,
        rules.max_repeat_share,
        &allowed,
        TellKind::RepeatedOpener,
        &mut findings,
    );
    let (
        raw_repeated_closers,
        repeated_closers,
        raw_top_closer_share,
        top_closer_share,
        excluded_closers,
    ) = collect_repeats(
        closers,
        non_empty,
        rules.max_repeat_share,
        &allowed,
        TellKind::RepeatedCloser,
        &mut findings,
    );

    Ok(TellReport {
        replies: replies.len(),
        opener_tells,
        closer_tells,
        small_talk_lists,
        human_claims,
        max_repeat_share: rules.max_repeat_share,
        raw_repeated_openers,
        raw_repeated_closers,
        raw_top_opener_share,
        raw_top_closer_share,
        repeated_openers,
        repeated_closers,
        top_opener_share,
        top_closer_share,
        excluded_repeats: excluded_openers + excluded_closers,
        findings,
    })
}

const ENGLISH: &[&str] = &[
    "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "here", "his", "in", "is",
    "it", "its", "made", "not", "of", "on", "or", "that", "the", "they", "this", "to", "was", "we",
    "with", "you", "your",
];
const SPANISH: &[&str] = &[
    "al", "como", "con", "de", "del", "el", "en", "es", "esta", "hay", "la", "las", "los", "para",
    "por", "que", "se", "su", "sus", "un", "una",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Korean,
    English,
    Spanish,
    Russian,
    Japanese,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Hangul,
    Cyrillic,
    Kana,
    Latin,
}

pub(crate) fn keeps(reference: &str, said: &str) -> bool {
    match (tongue(reference), tongue(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

/// Latin is one script so short Spanish lines are not dropped as English; unknown script on either side passes.
pub(crate) fn same_script(reference: &str, said: &str) -> bool {
    match (script(reference), script(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

pub(crate) fn language(text: &str) -> Language {
    tongue(text).unwrap_or(Language::English)
}

fn non_latin(text: &str) -> Option<Language> {
    if text
        .chars()
        .any(|c| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{AC00}'..='\u{D7A3}'))
    {
        Some(Language::Korean)
    } else if text.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}')) {
        Some(Language::Russian)
    } else if text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30FF}')) {
        Some(Language::Japanese)
    } else {
        None
    }
}

fn script(text: &str) -> Option<Script> {
    let text = aside(text);
    match non_latin(&text) {
        Some(Language::Korean) => Some(Script::Hangul),
        Some(Language::Russian) => Some(Script::Cyrillic),
        Some(Language::Japanese) => Some(Script::Kana),
        _ if text.chars().any(|c| c.is_ascii_alphabetic()) => Some(Script::Latin),
        _ => None,
    }
}

fn holds_language(class: &Regex, answer: &str) -> bool {
    let flags = [
        (class.is_match("가"), Language::Korean),
        (class.is_match("A"), Language::English),
        (class.is_match("Я"), Language::Russian),
        (class.is_match("あ"), Language::Japanese),
    ];
    let matched: Vec<_> = flags
        .iter()
        .filter(|(hit, _)| *hit)
        .map(|(_, l)| *l)
        .collect();
    if matched.len() == 1 {
        return tongue(answer) == Some(matched[0]);
    }
    let mut buf = [0; 4];
    let (letters, of_class) =
        aside(answer)
            .chars()
            .filter(|c| c.is_alphabetic())
            .fold((0, 0), |(all, hit), c| {
                (
                    all + 1,
                    hit + usize::from(class.is_match(c.encode_utf8(&mut buf))),
                )
            });
    of_class * 2 > letters
}

pub(crate) fn tongue(text: &str) -> Option<Language> {
    let text = aside(text);
    if let Some(lang) = non_latin(&text) {
        return Some(lang);
    }
    let (mut spanish, mut english, mut latin) = (0, 0, 0);
    for word in text.split(|c: char| !c.is_alphabetic()) {
        if word.chars().count() < 2 || word.chars().all(|c| c.is_ascii_uppercase()) {
            continue;
        }
        let lower = word.to_lowercase();
        if !lower
            .chars()
            .all(|c| c.is_ascii_alphabetic() || "áéíóúüñ".contains(c))
        {
            continue;
        }
        latin += 1;
        spanish += usize::from(SPANISH.contains(&lower.as_str()));
        english += usize::from(ENGLISH.contains(&lower.as_str()));
    }
    if spanish > english {
        Some(Language::Spanish)
    } else if latin > 0 {
        Some(Language::English)
    } else {
        None
    }
}

/// Drops quotations and `code` so embedded tokens like `API` do not decide language.
fn aside(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        let end = match ch {
            '`' => Some('`'),
            '"' => Some('"'),
            '「' => Some('」'),
            _ => None,
        };
        if let Some(end) = end {
            for next in chars.by_ref() {
                if next == end {
                    break;
                }
            }
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sentence {
    Statement,
    Question,
}

impl Sentence {
    fn of(said: &str) -> Self {
        if said
            .trim_end_matches(|c: char| QUOTES.contains(&c))
            .ends_with('?')
        {
            Self::Question
        } else {
            Self::Statement
        }
    }
}

fn split_line<'a>(line: &'a str, require_space: bool, out: &mut Vec<&'a str>) {
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((at, mark)) = chars.next() {
        if !ENDS.contains(&mark) {
            continue;
        }
        let mut end = at + mark.len_utf8();
        while let Some((at, closing)) =
            chars.next_if(|(_, c)| ENDS.contains(c) || QUOTES.contains(c))
        {
            end = at + closing.len_utf8();
        }
        if !require_space || chars.peek().is_none_or(|(_, c)| c.is_whitespace()) {
            out.push(&line[start..end]);
            start = end;
        }
    }
    out.push(&line[start..]);
}

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        split_line(line, false, &mut out);
    }
    out.into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

pub(super) fn prose_sentences(text: &str) -> Vec<&str> {
    let (mut fence, mut out) = (None::<(char, usize)>, Vec::new());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mark = trimmed.chars().next().filter(|c| ['`', '~'].contains(c));
        let run = mark.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match (fence, mark) {
            (None, Some(m)) if run >= 3 => {
                fence = Some((m, run));
                continue;
            }
            (Some((open, len)), Some(m))
                if m == open && run >= len && trimmed[run..].trim().is_empty() =>
            {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            _ => {}
        }
        split_line(line, true, &mut out);
    }
    out.into_iter()
        .map(str::trim)
        .filter(|s| s.chars().any(char::is_alphabetic))
        .collect()
}

/// One non-empty line and one sentence; a period inside a token like `report.pdf` ends nothing.
pub(crate) fn sole_sentence(text: &str) -> bool {
    let mut lines = text.trim().lines().filter(|l| !l.trim().is_empty());
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return false;
    };
    let mut parts = Vec::new();
    split_line(line, true, &mut parts);
    parts.into_iter().filter(|s| !s.trim().is_empty()).count() == 1
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern(Regex);

impl TryFrom<String> for Pattern {
    type Error = regex::Error;
    fn try_from(pattern: String) -> Result<Self, Self::Error> {
        Regex::new(&pattern).map(Self)
    }
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Letters(Regex);

impl TryFrom<String> for Letters {
    type Error = regex::Error;
    fn try_from(class: String) -> Result<Self, Self::Error> {
        Regex::new(&format!("^(?:{class})$")).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(pattern: &str) -> Regex {
        Regex::new(&format!("^(?:{pattern})$")).unwrap()
    }

    #[test]
    fn keeps_and_holds_language_respect_script_and_function_words() {
        for (reference, said, pattern, ok) in [
            ("API 개선", "API 개선 완료", r"\p{Hangul}", true),
            (
                "Find chair vendors",
                "Buscar proveedores de sillas",
                r"\p{Latin}",
                false,
            ),
            (
                "Find chair vendors",
                "The search for chair vendors made no progress.",
                r"\p{Latin}",
                true,
            ),
        ] {
            assert_eq!(keeps(reference, said), ok, "{reference:?} -> {said:?}");
            assert_eq!(holds_language(&class(pattern), said), ok, "{said:?}");
        }
        assert!(holds_language(
            &class(r"\p{Latin}"),
            "Which door, Keeper, aye?\nNorth\nSouth"
        ));
        assert!(!keeps("探す", "Искать"));
    }

    #[test]
    fn sole_sentence_requires_one_line_and_sentence_and_ignores_dot_tokens() {
        for (text, ok) in [
            ("The search for chair vendors made no progress.", true),
            ("API 개선 완료", true),
            ("Update the app to v1.2.3 tonight?", true),
            ("Send report.pdf to the accountant?", true),
            ("Move the site to example.com?", true),
            ("Keep the 3.5 kg box or the small one?", true),
            (
                "The search made no progress.\nYou should change the plan.",
                false,
            ),
            (
                "The search made no progress. You should change the plan.",
                false,
            ),
            (
                "Keep the old backups after the move? If there is no answer, I will delete them in a week.",
                false,
            ),
            ("Send report.pdf now? It is ready.", false),
        ] {
            assert_eq!(sole_sentence(text), ok, "{text:?}");
        }
    }

    #[test]
    fn first_check_reads_first_sentence_by_default_and_whole_first_bubble_when_requested() {
        let sent_check: Check = serde_json::from_value(
            serde_json::json!({"check": "first", "patterns": ["(?i)\\bfriday\\b"]}),
        )
        .unwrap();
        let msg_check: Check = serde_json::from_value(
            serde_json::json!({"check": "first", "patterns": ["(?i)\\bfriday\\b"], "message": true}),
        )
        .unwrap();
        let said_with = |bubbles: Vec<&str>| Said {
            text: bubbles.join("\n\n"),
            prose: bubbles.join("\n\n"),
            messages: bubbles.iter().map(|s| (*s).to_owned()).collect(),
            bubbles: bubbles.into_iter().map(str::to_owned).collect(),
            opened: Vec::new(),
            questions: 0,
            judgements: 0,
            open_recommendations: Vec::new(),
            looked_up_first: false,
        };
        let second_sentence = said_with(vec!["One thing, Keeper. The oil is due Friday."]);
        assert!(!sent_check.holds(&second_sentence));
        assert!(msg_check.holds(&second_sentence));
        let second_bubble = said_with(vec!["One thing, Keeper.", "The oil is due Friday."]);
        assert!(!msg_check.holds(&second_bubble));
    }
}
