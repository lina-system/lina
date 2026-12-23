//! A correction the person writes on a done goal opens one goal that follows it (lina#55, lina#54). The goal opens in
//! the transaction that stores the person's message, and a message's client id is stored once, so a retry or a race of
//! one message opens one goal and two messages open two, in the order they were stored. The message is also kept as
//! feedback on each decision the done goal's finish lists (lina#1684).

use std::time::Duration;

use uuid::Uuid;

use super::{GoalId, goal_closed, goal_follow, read, session};
use crate::store::{AgentId, StoreError, Transaction};

const DONE: &str = "SELECT goal_id, title, direction, purpose, area, line FROM goals.goals
    WHERE conversation_id = $1 AND goal_id::text = $2 AND state = 'done'";
/// Goals opened in one transaction share `now()`, and `followed_by` lists by `created_at`: two corrections stored
/// together, as steers of one turn are, keep the order they were stored in.
const STORED_AT: &str = "UPDATE goals.goals SET created_at = clock_timestamp() WHERE goal_id = $1";
/// `$3` is the goal's finish as its item shows it, and `state_at` tells that end from one whose done mark was undone.
/// `$4` are the messages this one is one instruction with: once one of them is kept for this finish, it adds nothing.
const FEEDBACK: &str =
    "INSERT INTO goals.decision_feedback (message_uid, decision_id, goal_id, finished_at)
    SELECT $1, (d ->> 'decision')::bigint, g.goal_id, g.state_at
    FROM goals.goals g, jsonb_array_elements($3::jsonb -> 'decisions') d WHERE g.goal_id = $2
        AND NOT EXISTS (SELECT FROM goals.decision_feedback f
            WHERE f.goal_id = g.goal_id AND f.finished_at = g.state_at AND f.message_uid = ANY($4))";

/// The person's message as a correction reads it.
pub(crate) struct Said<'a> {
    /// The message's `talk.messages.uid`.
    pub(crate) uid: &'a str,
    /// The item the message was written on.
    pub(crate) item: Option<&'a str>,
    /// The uids of the earlier messages this one is one instruction with, as `retry_of` links them.
    pub(crate) earlier: &'a [String],
    /// What the person typed, without what the core added for references and files.
    pub(crate) typed: &'a str,
    /// The words the model reads.
    pub(crate) words: &'a str,
}

/// Opens the goal that follows a done goal when the person's message on its own item, in its conversation, corrects
/// its result, and keeps the message as feedback on the decisions of the finish they reviewed. A question, thanks, a
/// message on one of its to-dos or in another conversation, and an agent the core no longer serves open none.
pub(crate) async fn on_correction(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    said: Said<'_>,
) -> Result<Option<GoalId>, StoreError> {
    let Some(item) = said.item.filter(|_| corrects(said.typed)) else {
        return Ok(None);
    };
    let Some(done) = tx.query_opt(DONE, &[&conversation, &item]).await? else {
        return Ok(None);
    };
    let old: Uuid = done.get(0);
    let Some(closed) = goal_closed(tx, agent, GoalId(old)).await? else {
        return Ok(None);
    };
    let Some(taker) = session::taker(tx, agent).await? else {
        return Ok(None);
    };
    let (title, direction, line): (&str, &str, &str) = (done.get(1), done.get(2), done.get(5));
    let direction = format!(
        "{direction}\n\nThis goal follows goal {old} \"{title}\", which ended with: {line}\n\
         The person's correction of that result: {}",
        said.words
    );
    let goal = session::open(
        tx,
        agent,
        &taker.row,
        title,
        &direction,
        None,
        done.get(3),
        done.get(4),
        None,
    )
    .await?;
    tx.execute(STORED_AT, &[&goal.0]).await?;
    goal_follow(tx, goal, closed).await?;
    if let Some(reviewed) = read::item(tx, old, Duration::ZERO).await? {
        tx.execute(
            FEEDBACK,
            &[&said.uid, &old, reviewed.finish(), &said.earlier],
        )
        .await?;
    }
    Ok(Some(goal))
}

/// What one sentence of the person's message does with a done goal's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    /// Thanks for it or accepts it.
    Thanks,
    /// Asks about it, or asks to be told something about it.
    Asks,
    /// Says what is still wanted of it: a statement, an instruction, or a request asked as a question.
    Wants,
}

const QUESTION: [char; 3] = ['?', '？', '؟'];
const ENDS: [char; 8] = ['?', '？', '؟', '.', '!', '。', '！', '\n'];

/// Every word of a sentence that only thanks or accepts.
const THANKS: &str = "thanks thank you thx ty tysm so very much a lot ok okay k great perfect nice cool awesome amazing \
    excellent wonderful brilliant good fine looks look got it all sounds job work well done this that that's it's is lgtm \
    yes yep yeah sure noted understood love cheers \
    고마워 고마워요 고맙습니다 감사 감사해 감사해요 감사합니다 감사드립니다 땡큐 좋아 좋아요 좋네 좋네요 좋습니다 오케이 ㅇㅋ \
    알겠어 알겠어요 알겠습니다 알았어 알았어요 확인했어 확인했어요 확인했습니다 넵 네 예 응 굿 완벽해 완벽해요 최고 최고야 \
    최고예요 수고했어 수고했어요 수고하셨습니다 잘했어 잘했어요 훌륭해 훌륭해요 멋져 멋져요 정말 진짜 너무 아주 완전 really";
/// Words before what a sentence asks or says, which change neither.
const SOFT: &str = "please pls kindly just also so and but then ok okay hey oh actually now mind possibly perhaps maybe really still already ever";
/// Modals that, with `you` or `we` after them, may ask for something to be done.
const MODALS: &str = "could can would will couldn't can't wouldn't won't";
/// Verbs that, after `could you` or `can we`, ask what is or was rather than for something to be done
/// (`Can we trust these numbers?`, `Could you have used an outdated source?`, `Would you recommend April?`).
const STATES: &str = "know see remember recall think believe trust rely expect assume guess \
    understand mean agree recommend suggest prefer like want need confirm verify";
/// After `could you be`, what a guess about the result names: being wrong or sure of it. Any other complement asks for
/// the result written another way (`Could you be more concise?`).
const DOUBTS: &str =
    "wrong mistaken sure certain confident aware right correct accurate outdated stale off";
/// Past forms that do not end in `-ed`: after `could you have` they guess at what was done, and after `and` they go on
/// telling what was done rather than start an instruction.
const PAST_FORMS: &str = "was were had did been done chose chosen took taken made got gotten gave given saw seen went \
    gone came found left sent wrote written kept built ran told said thought knew known meant held brought bought caught \
    taught heard felt paid sold spoke spoken broke broken drove driven fell fallen flew flown grew grown threw thrown drew \
    drawn wore worn won lost spent lent bent met sat stood understood forgot forgotten began begun drank drunk swam swum";
/// Past participles spelled as their plain form: past only after `have` (`could you have read`), plain after `and`
/// (`and set the title to April`).
const SAME_FORMS: &str = "read put set run cut hit let quit spread";
/// Verbs whose plain form ends in `-ed`, `-ing` or `-s` as an inflected form would.
const PLAIN_FORMS: &str = "embed need feed seed speed shred proceed succeed exceed bleed breed heed shed wed bring ring sing \
    ping string swing fling cling";
/// Verbs that ask to be told something rather than for the result to change.
const TELLS: &str = "tell explain describe clarify remind say";
/// Verbs that make an output: they ask to be told something only about what the result is or rests on
/// (`show me which source you used`), and otherwise for the result made another way (`list the rows in descending order`).
const SHOWS: &str = "show list summarize summarise share";
/// Words that open what a request to show asks to be told (`which source you used`, `whether it is final`).
const ASKS_WHAT: &str = "what which who whom whose where when why how whether if";
/// What the result rests on: showing it tells, it does not change the result.
const GROUNDS: &str =
    "source sources reference references citation citations evidence reasoning link links";
/// Words that open no instruction: they start a noun phrase, a question or a clause of telling
/// (`Tell me the sources and the dates`, `Explain why you chose March and how you calculated it`).
const OPENS_NO_INSTRUCTION: &str = "the a an this that these those my your our its their his her it them all both each \
    every in on of for to with from by about as at not no more less other another some any i you we they he she me us is are \
    am was were has had does did can could would will should shall may might must";
/// Words that, second after a verb, show it acts on something (`and update the chart`). None of them can follow a noun
/// joined by `and` (`March and April instead of May`, `March and April to compute it`).
const ACTS_ON: &str = "the a an it them this that these those my your our its their all";
/// Verbs that, before `to`, ask for the result moved to something else (`and switch to the April report`).
const TO_VERBS: &str = "switch change revert move go stick point convert default";
/// Auxiliaries that open a question by themselves. `do`, `have`, `don't` and `haven't` open one only before who does
/// it, since they also open an instruction (`Don't include cancelled orders`).
const AUXILIARIES: &str = "did does is are was were has had am can could would will should shall may might didn't \
    doesn't isn't aren't wasn't weren't hasn't can't couldn't wouldn't won't shouldn't";
const WH: &str = "what which who whom whose where when why how";
const WHO: &str = "you i we they it he she this that these those";
/// Endings, written without spaces, that ask someone to do what comes before them.
const KO_ASKS_FOR: &str = "줘 줘요 줘라 주라 주세요 주십시오 줄래 줄래요 주실래 주실래요 주시겠어 주시겠어요 주시겠습니까 \
    면안돼 면안돼요 면안될까 면안될까요 면안되나요";
/// Stems, written without spaces, that ask whether someone can do what comes before them for the person; any short
/// ending may follow (`줄 수 있어`, `주실 수 있어요`, `주실 수 있으신가요`).
const KO_CAN_FOR: &str = "줄수있 주실수있";
/// The longest ending, in syllables, after a `KO_CAN_FOR` stem (`으신가요`).
const KO_CAN_ENDING: usize = 4;
/// Last words that ask whether the result is right, sure, current or finished (`이거 맞아`, `다 끝났어`).
const KO_CONFIRMS: &str = "맞아 맞아요 맞지 맞죠 맞나 맞습니까 확실해 확실해요 확실하지 확실하죠 진짜야 진짜예요 진짜지 \
    정말이야 정말이에요 최신이야 최신이에요 최신이지 최신이죠 정확해 정확해요 끝났어 끝났어요 끝났지 끝났죠 됐어 됐어요 \
    완료됐어 완료됐어요";
/// Words that may come before a `KO_CONFIRMS` word: they point at the result or soften the question, and none of them
/// negates it (`이거 안 맞아` corrects).
const KO_POINTERS: &str = "이거 이게 이건 이것 이것이 이것은 그거 그게 그건 저거 저게 저건 결과 결과가 결과는 다 전부 모두 \
    정말 진짜 이제 지금 혹시";
/// Verb stems that ask to be told something rather than for the result to change.
const KO_TELLS: &str = "알려 설명해 말해 얘기해 이야기해 가르쳐";
/// Verb stems that make an output, read as `SHOWS` is.
const KO_SHOWS: &str = "보여 공유해 정리해";
/// What the result rests on, read as `GROUNDS` is.
const KO_GROUNDS: &str = "출처 근거 참고 링크";
/// Question words, which may carry a particle (`뭐가`, `어디서`).
const KO_WH: &str = "어떤 어느 무슨 무엇 뭐 뭘 왜 어디 언제 누가 누구 몇 얼마 얼마나 어떻게";
/// Particles that may follow a clause closed by `-ㄴ지` or `-ㄹ지` (`누가 승인했는지에 따라`). Only a request reads them, so a
/// plain question keeps the shorter list in `closes`.
const KO_CLOSED_BY: &str = "에는 에도 에서 으로 에 은 을 이 의 로 만 과 와";
/// Quote marks and the marks that close them.
const QUOTES: [(char, char); 6] = [
    ('"', '"'),
    ('“', '”'),
    ('‘', '’'),
    ('\'', '\''),
    ('「', '」'),
    ('『', '』'),
];
/// Endings, written without spaces, of a question.
const KO_QUESTION_ENDS: &str =
    "나요 니 냐 까 까요 가요 는지 는지요 습니까 궁금해 궁금해요 궁금합니다";

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// A message corrects the result when one of its sentences says what is still wanted of it. Thanks and questions,
/// with a question mark or without one, leave it as it is; a request to change it does not, however it is asked.
fn corrects(typed: &str) -> bool {
    sentences(typed)
        .into_iter()
        .any(|(sentence, asked)| says(sentence, asked) == Says::Wants)
}

/// Each sentence, and whether it ends in a question mark. A full-width mark ends a sentence where it stands. Any other
/// mark ends one only before a space, another mark or the end, so `docs.python.org` and `1.2` stay inside their
/// sentence. A line break ends one only before a blank line or after a line of thanks, so a question written across
/// lines stays one question.
fn sentences(text: &str) -> Vec<(&str, bool)> {
    let mut found = Vec::new();
    let mut start = 0;
    for (at, c) in text.char_indices() {
        let after = at + c.len_utf8();
        let next = text[after..].chars().next();
        let ends = match c {
            '。' | '！' | '？' => true,
            '.' if is_number(text[start..at].trim()) => false,
            '?' | '!' | '.' | '؟' => next.is_none_or(|n| n.is_whitespace() || ENDS.contains(&n)),
            '\n' => {
                text[after..]
                    .trim_start_matches([' ', '\t', '\r'])
                    .starts_with('\n')
                    || thanks(&words(&text[start..at]))
            }
            _ => false,
        };
        if ends {
            found.extend(sentence(&text[start..after]));
            start = after;
        }
    }
    found.extend(sentence(&text[start..]));
    found
}

fn sentence(piece: &str) -> Option<(&str, bool)> {
    let asked = piece.trim_end().ends_with(QUESTION);
    let sentence = piece.trim_matches(|c: char| c.is_whitespace() || ENDS.contains(&c));
    (!sentence.is_empty()).then_some((sentence, asked))
}

fn words(sentence: &str) -> Vec<String> {
    sentence
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .map(|w| w.replace('’', "'").trim_matches('\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Words that only thank or accept, or none at all.
fn thanks(words: &[String]) -> bool {
    let laughs = |w: &str| w.chars().all(|c| matches!(c, 'ㅋ' | 'ㅎ'));
    words
        .iter()
        .all(|w| listed(THANKS, w) || laughs(w.as_str()))
}

fn says(sentence: &str, asked: bool) -> Says {
    let words = words(past_thanks(past_number(sentence)));
    if thanks(&words) {
        return Says::Thanks;
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let compact = words.concat();
    let outside = self::words(&unquoted(sentence));
    let outside: Vec<&str> = outside.iter().map(String::as_str).collect();
    if let Some(says) = request(&words).or_else(|| request_ko(&outside, &compact)) {
        return says;
    }
    if asked || question(&words) || question_ko(&words, &compact) {
        Says::Asks
    } else {
        Says::Wants
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
}

/// The sentence after the number that marks it as an item of a list: `1. `, `2) `, `(3) `.
fn past_number(sentence: &str) -> &str {
    let after = match sentence.strip_prefix('(') {
        Some(rest) => past_digits(rest).and_then(|rest| rest.strip_prefix(')')),
        None => past_digits(sentence).and_then(|rest| rest.strip_prefix(['.', ')'])),
    };
    after
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .unwrap_or(sentence)
}

fn past_digits(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() == text.len() {
        None
    } else {
        Some(rest)
    }
}

/// The sentence after the clauses before it that only thank or accept (`Thanks, could you ...`, `고마워, ...`).
fn past_thanks(sentence: &str) -> &str {
    let mut rest = sentence;
    while let Some((clause, after)) = rest.split_once([',', '，', '、', ';', ':'])
        && thanks(&words(clause))
    {
        rest = after;
    }
    rest
}

fn skip_soft<'a, 'w>(words: &'a [&'w str]) -> &'a [&'w str] {
    let soft = words.iter().take_while(|w| listed(SOFT, w)).count();
    &words[soft..]
}

/// A request, read by its first clause, unless a later clause asks for a change (`Please explain why you chose March and
/// update the chart`).
fn request(words: &[&str]) -> Option<Says> {
    let says = first_request(words);
    if says == Some(Says::Asks) && then_instructs(words) {
        return Some(Says::Wants);
    }
    says
}

/// Whether a clause after `and` or `but` tells the agent to change something (`... and update the chart to April`).
fn then_instructs(words: &[&str]) -> bool {
    words
        .iter()
        .enumerate()
        .filter(|(_, w)| matches!(**w, "and" | "but"))
        .any(|(at, _)| instructs(skip_soft(&words[at + 1..])))
}

/// Reads the clause by its own first request only: `then_instructs` already tries each later clause once, and reading the
/// rest again here would repeat that for every overlapping suffix.
fn instructs(clause: &[&str]) -> bool {
    if first_request(clause) == Some(Says::Wants) {
        return true;
    }
    match clause {
        ["don't", next, ..] | ["do", "not", next, ..] => !listed(WHO, next),
        [first, ..]
            if listed(ASKS_WHAT, first)
                || verb_in(TELLS, first)
                || verb_in(SHOWS, first)
                || listed(GROUNDS, first)
                || listed(OPENS_NO_INSTRUCTION, first)
                || inflected(first) =>
        {
            false
        }
        [verb, "to", ..] => verb_in(TO_VERBS, verb),
        [_, second, ..] => listed(ACTS_ON, second),
        _ => false,
    }
}

/// `could you ...`, `can we ...`, and an instruction to tell or show. Asking to be told something, or what is or was, asks;
/// asking `you` or `we` to do anything else wants it. A modal before any other subject asks (`Can it handle April?`).
fn first_request(words: &[&str]) -> Option<Says> {
    let (modal, verb) = match skip_soft(words) {
        [modal, "you" | "we", rest @ ..] if listed(MODALS, modal) => (true, skip_soft(rest)),
        rest => (false, rest),
    };
    match verb {
        ["let", "me", "know", ..] => Some(Says::Asks),
        [verb, ..] if verb_in(TELLS, verb) => Some(Says::Asks),
        [verb, shown @ ..] if verb_in(SHOWS, verb) => Some(if about_the_result(shown) {
            Says::Asks
        } else {
            Says::Wants
        }),
        ["be" | "been", rest @ ..] if modal => Some(if guesses(skip_soft(rest)) {
            Says::Asks
        } else {
            Says::Wants
        }),
        ["have" | "has" | "had", rest @ ..] if modal => {
            let rest = skip_soft(rest);
            Some(if perfect(rest) || about_the_result(rest) {
                Says::Asks
            } else {
                Says::Wants
            })
        }
        [verb, ..] if modal && verb_in(STATES, verb) => Some(Says::Asks),
        _ if modal => Some(Says::Wants),
        _ => None,
    }
}

/// `be using`, `be wrong`: a guess at the result, not a way to write it.
fn guesses(complement: &[&str]) -> bool {
    match complement {
        [] => true,
        [first, ..] => first.ends_with("ing") || listed(DOUBTS, first),
    }
}

/// `have used`, `have to`: a guess at what was done, not a result to have (`have the chart regenerated`).
/// A past form: `used`, `chose`, but not `embed`.
fn past(word: &str) -> bool {
    listed(PAST_FORMS, word) || (word.ends_with("ed") && !listed(PLAIN_FORMS, word))
}

/// A verb form no instruction starts with, so a clause it opens goes on telling what was or is done
/// (`... and used the old source`, `... and includes it`, `... and keeping it`).
fn inflected(word: &str) -> bool {
    let plain = listed(PLAIN_FORMS, word);
    let third_person = word.ends_with('s')
        && !["ss", "us", "as", "is"]
            .iter()
            .any(|end| word.ends_with(end));
    past(word) || (!plain && (word.ends_with("ing") || third_person))
}

fn perfect(rest: &[&str]) -> bool {
    match rest {
        [] | ["to", ..] => true,
        [first, ..] => past(first) || listed(SAME_FORMS, first),
    }
}

/// Whether what a request to show names is a question about the result or what it rests on.
fn about_the_result(shown: &[&str]) -> bool {
    let shown = match shown {
        ["me" | "us", rest @ ..] => rest,
        rest => rest,
    };
    let object = shown
        .iter()
        .find(|w| !matches!(**w, "the" | "your" | "all" | "of" | "those" | "these"));
    match shown.first() {
        Some(first) if listed(ASKS_WHAT, first) => true,
        _ => object.is_some_and(|w| listed(GROUNDS, w)),
    }
}

/// A verb of `list`, also in its `-ing` form: `telling` reads as `tell`, `having` as `have`.
fn verb_in(list: &str, verb: &str) -> bool {
    listed(list, verb)
        || verb
            .strip_suffix("ing")
            .is_some_and(|stem| listed(list, stem) || listed(list, &format!("{stem}e")))
}

/// `...해 줄래`, `...해 주세요`, `...하면 안 돼`: asking to be told something, or to be shown what the result is or rests
/// on, asks; asking for anything else wants it.
fn request_ko(outside: &[&str], compact: &str) -> Option<Says> {
    let (rest, can) = asked_for(compact)?;
    let verb = rest
        .strip_suffix("주시")
        .or_else(|| rest.strip_suffix('주'))
        .unwrap_or(rest);
    let tells = KO_TELLS.split_whitespace().any(|t| verb.ends_with(t));
    let shown = KO_SHOWS
        .split_whitespace()
        .find_map(|show| verb.strip_suffix(show));
    let about_the_result = shown.is_some_and(|shown| {
        shown.ends_with('지')
            || KO_WH.split_whitespace().any(|q| shown.contains(q))
            || KO_GROUNDS.split_whitespace().any(|g| shown.contains(g))
    });
    Some(
        if tells || about_the_result || (can && asks_what_is_possible(outside)) {
            Says::Asks
        } else {
            Says::Wants
        },
    )
}

/// A question without a question mark: an auxiliary first, or a question word with a verb straight after it or its noun.
fn question(words: &[&str]) -> bool {
    match skip_soft(words) {
        ["do" | "have" | "don't" | "haven't", who, ..] => listed(WHO, who),
        [first, ..] if listed(AUXILIARIES, first) => true,
        [first, ..] if first.strip_suffix("'s").is_some_and(|wh| listed(WH, wh)) => true,
        [first, rest @ ..] if listed(WH, first) => wh_question(first, rest),
        _ => false,
    }
}

/// A question word asks when a verb comes straight after it or after its noun (`why is it blue`, `which source did you
/// use`, `who approved this`). A subject straight after it opens a clause instead (`when you regenerate the chart, use
/// April`, `what I need is the totals`), and so does a verb a later `is` answers (`what changed is the title`).
fn wh_question(wh: &str, rest: &[&str]) -> bool {
    let leads =
        |w: &str| listed(AUXILIARIES, w) || matches!(w, "do" | "have" | "don't" | "haven't");
    match rest {
        [] | ["not" | "about", ..] => true,
        [next, ..] if leads(next) => true,
        [next, ..] if listed(WHO, next) => false,
        [next, after @ ..] if matches!(wh, "who" | "what") && inflected(next) => !after
            .iter()
            .any(|w| matches!(*w, "is" | "are" | "was" | "were")),
        _ if matches!(wh, "which" | "what" | "whose" | "how") => {
            let noun = rest
                .iter()
                .take_while(|&&w| !leads(w) && !listed(WHO, w))
                .count();
            (1..=3).contains(&noun) && rest.get(noun).is_some_and(|&w| leads(w))
        }
        _ => false,
    }
}

/// `줄 수 있` and `주실 수 있` ask a question when the action has an unknown participant, time, place,
/// amount or manner. Read back to the clause boundary so `무슨 일이 있어도` qualifies the whole request.
/// Prefer a visible follow-up to silently losing a correction when the evidence is weak.
fn asks_what_is_possible(words: &[&str]) -> bool {
    const CASE: &str = "이 가 을 를 의 에 에서 서 에게 한테 로 으로 와 과 부터 까지";
    const CLAUSE: &str = "아도 어도 해도 봐도 와도 줘도 가도 써도 더라도 든 든지";
    let mut condition = false;
    for (at, &word) in words.iter().enumerate().rev() {
        if closes(word, true) || CLAUSE.split_whitespace().any(|end| word.ends_with(end)) {
            break;
        }
        // A condition can itself ask for the method (`어떻게 설정하면`).
        if matches!(word, "어떻게" | "왜") {
            return true;
        }
        condition |= word.ends_with('면');
        if condition {
            continue;
        }
        let next = words.get(at + 1).copied().unwrap_or_default();
        let marked = CASE.split_whitespace().any(|p| next.ends_with(p));
        let asks = match word {
            "누가" | "뭘" | "얼마나" | "언제쯤" => true,
            "어떤" | "어느" | "무슨" => marked,
            "몇" => next == "개" || marked,
            "얼마" => next == "동안",
            _ => ["누구", "무엇", "뭐", "언제", "어디", "얼마"]
                .iter()
                .any(|wh| {
                    word.strip_prefix(wh)
                        .is_some_and(|p| p.is_empty() || listed(CASE, p))
                }),
        };
        if asks {
            return true;
        }
    }
    false
}

/// The sentence with quoted text left out: what is quoted is text to write, not what the sentence asks (`제목을
/// "어떻게 시작할까"로 바꿔 주실 수 있어요?`). A quote mark with no closing one is kept.
fn unquoted(sentence: &str) -> String {
    let mut kept = String::new();
    let mut rest = sentence;
    while let Some((at, close, after)) = rest.char_indices().find_map(|(at, c)| {
        let (_, close) = QUOTES.iter().find(|(open, _)| *open == c)?;
        let after = &rest[at + c.len_utf8()..];
        after.find(*close).map(|end| (at, *close, &after[end..]))
    }) {
        kept.push_str(&rest[..at]);
        kept.push(' ');
        rest = &after[close.len_utf8()..];
    }
    kept.push_str(rest);
    kept
}

/// What comes before an ending that asks someone to do it for the person, or before `줄 수 있` and a short ending, and
/// whether it was the second: asking whether someone can is a question only when it keeps a question word.
fn asked_for(compact: &str) -> Option<(&str, bool)> {
    let ends = KO_ASKS_FOR
        .split_whitespace()
        .find_map(|end| compact.strip_suffix(end))
        .map(|rest| (rest, false));
    ends.or_else(|| {
        KO_CAN_FOR.split_whitespace().find_map(|stem| {
            let (rest, ending) = compact.rsplit_once(stem)?;
            let short = ending.chars().count() <= KO_CAN_ENDING;
            (short && ending.chars().all(|c| ('가'..='힣').contains(&c))).then_some((rest, true))
        })
    })
}

/// A question without a mark whose last word asks whether the result is right or done, with nothing before it but
/// words that point at the result (`이거 맞아`, `다 끝났어`).
fn confirms(words: &[&str]) -> bool {
    words.split_last().is_some_and(|(last, before)| {
        listed(KO_CONFIRMS, last) && before.iter().all(|w| listed(KO_POINTERS, w))
    })
}

/// A plain question needs only a question prefix (`뭐죠`, `누구세요`) outside a named question.
fn question_ko(words: &[&str], compact: &str) -> bool {
    let inner = &words[..words.len().saturating_sub(1)];
    let start = inner
        .iter()
        .rposition(|w| closes(w, false))
        .map_or(0, |i| i + 1);
    words[start..].iter().any(|word| {
        !word.starts_with("왜냐") && KO_WH.split_whitespace().any(|q| word.starts_with(q))
    }) || confirms(words)
        || KO_QUESTION_ENDS
            .split_whitespace()
            .any(|end| compact.ends_with(end))
}

/// A word that ends a clause naming a question: `승인했는지`, `할지`, `무엇인지를`.
fn closes(word: &str, particles: bool) -> bool {
    let more = if particles { KO_CLOSED_BY } else { "" };
    let word = more
        .split_whitespace()
        .chain(["를", "가", "도", "는"])
        .find_map(|particle| word.strip_suffix(particle))
        .unwrap_or(word);
    let Some(stem) = word.strip_suffix('지') else {
        return false;
    };
    // A Hangul syllable's final consonant is its offset from 가 modulo 28: 4 is ㄴ, 8 is ㄹ.
    stem.chars()
        .next_back()
        .and_then(|last| u32::from(last).checked_sub(0xAC00))
        .is_some_and(|at| at < 11172 && matches!(at % 28, 4 | 8))
}

/// Returns `None` if the target does not exist for `agent`, `Some(None)` if it is still open,
/// or `Some(Some(closed_at))` when it has ended (`state = 'done'`, or `'dropped'` for a task).
pub(crate) async fn target_status(
    tx: &Transaction<'_>,
    agent: &AgentId,
    kind: &str,
    id: Uuid,
) -> Result<Option<Option<chrono::DateTime<chrono::Utc>>>, StoreError> {
    let sql = match kind {
        "goal" => {
            "SELECT CASE WHEN state = 'done' THEN state_at END FROM goals.goals WHERE goal_id = $1 AND agent = $2"
        }
        "todo" => {
            "SELECT CASE WHEN state = 'done' THEN state_at END FROM goals.todos WHERE todo_id = $1 AND (keeper = $2 OR assigned_agent = $2)"
        }
        "task" => {
            "SELECT CASE WHEN t.state IN ('done', 'dropped') THEN t.state_at END FROM goals.tasks t JOIN goals.goals g USING (goal_id) WHERE t.task_id = $1 AND (g.agent = $2 OR t.doer = $2)"
        }
        _ => return Ok(None),
    };
    Ok(tx
        .query_opt(sql, &[&id, &agent.as_str()])
        .await?
        .map(|row| {
            row.get::<_, Option<std::time::SystemTime>>(0)
                .map(Into::into)
        }))
}

/// Counts open to-dos owned by or assigned to `agent` (read-only snapshot for built-in routine checks).
pub(crate) async fn open_todo_count(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<i64, StoreError> {
    Ok(tx
        .query_one(
            "SELECT count(*)::bigint FROM goals.todos WHERE state = 'open' AND (keeper = $1 OR assigned_agent = $1)",
            &[&agent.as_str()],
        )
        .await?
        .get(0))
}

/// Returns `(state, title)` for a goal or to-do visible to `agent`, or `None` when absent.
pub(crate) async fn target_state(
    tx: &Transaction<'_>,
    agent: &AgentId,
    kind: &str,
    id: Uuid,
) -> Result<Option<(String, String)>, StoreError> {
    let sql = match kind {
        "goal" => "SELECT state, title FROM goals.goals WHERE goal_id = $1 AND agent = $2",
        "todo" => {
            "SELECT state, what FROM goals.todos WHERE todo_id = $1 AND (keeper = $2 OR assigned_agent = $2)"
        }
        _ => return Ok(None),
    };
    Ok(tx
        .query_opt(sql, &[&id, &agent.as_str()])
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

/// Returns `(state, title, due)` for a goal or to-do visible to `agent`, or `None` when absent.
pub(crate) async fn target_deadline(
    tx: &Transaction<'_>,
    agent: &AgentId,
    kind: &str,
    id: Uuid,
) -> Result<Option<(String, String, Option<chrono::NaiveDate>)>, StoreError> {
    let sql = match kind {
        "goal" => {
            "SELECT state, title, to_char(due, 'YYYY-MM-DD') FROM goals.goals WHERE goal_id = $1 AND agent = $2"
        }
        "todo" => {
            "SELECT state, what, to_char(due, 'YYYY-MM-DD') FROM goals.todos WHERE todo_id = $1 AND (keeper = $2 OR assigned_agent = $2)"
        }
        _ => return Ok(None),
    };
    Ok(tx
        .query_opt(sql, &[&id, &agent.as_str()])
        .await?
        .map(|row| {
            let due = row
                .get::<_, Option<String>>(2)
                .and_then(|s| chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());
            (row.get(0), row.get(1), due)
        }))
}

/// Returns the earliest due open goal or to-do for `agent` and how many open items are overdue on `today`.
pub(crate) async fn next_deadline(
    tx: &Transaction<'_>,
    agent: &AgentId,
    today: chrono::NaiveDate,
) -> Result<(Option<(String, String, chrono::NaiveDate)>, i64), StoreError> {
    const SQL: &str = "WITH upcoming AS (
            SELECT 'todo' AS kind, what AS title, due FROM goals.todos
            WHERE state = 'open' AND due IS NOT NULL AND (keeper = $1 OR assigned_agent = $1)
            UNION ALL
            SELECT 'goal' AS kind, title, due FROM goals.goals
            WHERE state = 'open' AND due IS NOT NULL AND agent = $1
        )
        SELECT kind, title, to_char(due, 'YYYY-MM-DD'),
               (SELECT count(*)::bigint FROM upcoming WHERE due < $2::text::date)
        FROM upcoming
        ORDER BY due ASC, kind ASC, title ASC
        LIMIT 1";
    let today_s = today.format("%Y-%m-%d").to_string();
    Ok(
        match tx.query_opt(SQL, &[&agent.as_str(), &today_s]).await? {
            Some(row) => {
                let due_s: String = row.get(2);
                let due = chrono::NaiveDate::parse_from_str(&due_s, "%Y-%m-%d")
                    .expect("to_char YYYY-MM-DD parses as NaiveDate");
                (Some((row.get(0), row.get(1), due)), row.get(3))
            }
            None => (None, 0),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::corrects;

    #[test]
    fn questions_and_thanks_correct_nothing() {
        for said in [
            "“누가 승인했는지” 표로 보여 줘",
            "“어떤 오류를 수정했는지” 목록으로 정리해 주세요",
            "어떤 오류가 재시도해도 남는지 표로 보여 줘",
            "얼마 동안 작동했는지 표로 보여 줘",
            "누가 와도 되는지 명단으로 정리해 주세요",
            "어디 가도 되는지 표로 보여 줘",
            "오류를 몇이나 고쳤는지 표로 보여 줘",
            "얼마 전에 배포했는지 표로 보여 줘",
            "담당자가 누구신지 표로 보여 줘",
            "담당자가 누구셨는지 표로 보여 줘",
            "이 도구가 몇 개의 오류를 잡아 줄 수 있습니까?",
            "어떻게 설정하면 오류를 잡아 줄 수 있습니까?",
            "이 코드가 어떤 오류를 잡아 줄 수 있습니까?",
            "얼마나 빨리 고쳐 줄 수 있어요?",
            "이거 뭐였나",
            "뭐뭐 수정했어",
            "왜 이미지가 왜곡됐어",
            "왜요",
            "이 결과가 뭐죠",
            "가격이 얼마죠",
            "담당자가 누구세요",
            "어디세요",
            "누구십니까",
            "이게 무엇입니까",
            "언제였죠",
            "제목을 \"시작\"으로 바꾸면 어떤 오류를 잡아 줄 수 있습니까?",
            "누구도 모르는 오류를 어떻게 찾아 줄 수 있어요?",
            "언제 제목을 4월로 바꿔 줄 수 있어요?",
            "언제쯤 제목을 4월로 바꿔 줄 수 있어요?",
            "누가 언제나처럼 바꿔 줄 수 있어요?",
            "어디도 안 바꾼 이유가 뭐죠",
            "\"누구\" 열은 누가 만들었어",
            "누구랑 확인했어",
            "몇개 고쳤어",
            "얼마예요",
            "어디어디 바꿨어",
            "뭐뭐 수정했는지 표로 보여 줘",
            "담당자가 누구였나",
            "출처가 어디였나",
            "이 도구가 무슨 형식을 지원해 줄 수 있어요?",
            "여기서 뭘 확인해 줄 수 있나요?",
            "어디까지 처리해 줄 수 있어?",
            "이거 맞아",
            "이거 맞아요",
            "이게 맞아",
            "이게 맞아요",
            "맞아",
            "맞아요",
            "맞지",
            "맞죠",
            "확실해",
            "확실해요",
            "진짜야",
            "진짜예요",
            "최신이야",
            "최신이에요",
            "끝났어",
            "끝났어요",
            "다 끝났어",
            "다 끝났어요",
            "이거 맞아?",
            "출처 알려 주실 수 있어요?",
            "어떤 출처를 썼는지 보여 주실 수 있어요?",
            "Which paint did you use?",
            "Which source did you use",
            "why is it blue",
            "Did you check the April numbers",
            "Is this the final version",
            "Do you have the sources",
            "Can I see the sources?",
            "Could you tell me which source you used?",
            "Please explain why you picked blue",
            "Let me know where the file is",
            "Would you mind showing me the sources",
            "Thanks!",
            "Thank you so much, looks great.",
            "ok",
            "LGTM 👍",
            "🙏",
            "Thanks! Which source did you use?",
            "Can we trust these numbers?",
            "Could you have used an outdated source?",
            "Could you be wrong about the date",
            "Did you use docs.python.org?",
            "Did you use version 1.2 or 1.3?",
            "Did you read report.final.pdf",
            "Did you use\nMarch or April\nfor these numbers?",
            "Thanks\nWhich source did you use",
            "Could you possibly have used an older release?",
            "Would you recommend April instead?",
            "Can it handle the April numbers?",
            "Could you show me which source you used?",
            "Could you list what sources you used",
            "Could you summarize why you picked April?",
            "Explain why you used April instead of March",
            "어떤 출처를 썼는지 보여줘",
            "근거를 알려줄래?",
            "Don't you think April is better?",
            "Don't they match?",
            "Thanks, why did you use March?",
            "Thanks, could you tell me which source you used?",
            "Thanks, but why did you pick March?",
            "누가 승인했는지",
            "누가 승인했는지 알 수 있나요",
            "누가 승인했는지 궁금해",
            "누가 승인했는지 왜 빠졌어",
            "왜 3월 숫자를 썼지",
            "Could you be using an outdated source?",
            "Could you be wrong about April?",
            "Could you still be missing April",
            "Could you have missed April?",
            "Could you have already checked the totals",
            "1. Which source did you use?",
            "1. Which source did you use",
            "1. Which source did you use?\n2. Did you check April?",
            "(1) Did you check April?",
            "1. 어떤 출처를 썼어?",
            "Explain March and April",
            "Tell me the sources and dates",
            "Tell me the sources and the dates",
            "Explain the pros and cons of April",
            "Explain why you chose March and how you calculated the total",
            "Explain why you chose March and tell me the sources",
            "Explain why you chose March and show me the sources",
            "왜 3월을 썼는지 설명하고 출처도 알려줘",
            "Could you explain why you chose March and used the old source?",
            "Could you tell me whether you checked the totals and included the cancelled orders?",
            "Could you explain why you picked March and skipped the April numbers?",
            "Could you explain why it uses March and includes the old source?",
            "Could you explain why you are using March and keeping the old source?",
            "Could you explain why you used March and April instead of May?",
            "Could you explain why you used March and April to compute the total?",
            "When did you run it",
            "Where are the sources",
            "How did you calculate the total",
            "How many rows did you include",
            "What is the source",
            "What's the source",
            "Who approved this",
            "What happened",
            "Whose numbers are these",
            "어떤 페인트 썼어? ",
            "어떤 자료 썼어",
            "출처가 뭐야",
            "왜 파란색으로 했어",
            "이거 다 끝났나요",
            "어디서 찾았는지 알려줘",
            "출처 설명해 줄래?",
            "고마워요",
            "완벽해요 감사합니다!",
            "오케이 ㅋㅋ",
            "どの色？",
            "ما اللون؟",
            "  ",
        ] {
            assert!(!corrects(said), "{said:?}");
        }
    }

    #[test]
    fn what_is_still_wanted_corrects_even_asked_as_a_question() {
        for said in [
            "무슨 일이 있어도 실행되게 고쳐 줄 수 있어요?",
            "얼마 전에 만든 표를 다시 만들어 줄 수 있어요?",
            "누가 봐도 읽기 쉽게 바꿔 줄 수 있어요?",
            "어디서 봐도 잘 보이게 바꿔 줄 수 있어요?",
            "누가 승인했는지에 따라 색을 바꿔 줄 수 있어요?",
            "얼마 안 남은 예산에 맞게 비용을 줄여 줄 수 있어요?",
            "몇 줄만 더 추가해 줄 수 있어요?",
            "몇 가지 오타를 고쳐 줄 수 있어요?",
            "누가 다시 봐도 읽기 쉽게 바꿔 줄 수 있어요?",
            "몇 개만 더 추가해 줄 수 있어요?",
            "몇 개만 지워 줄 수 있어요?",
            "어떤 오류가 나면 자동으로 재시도하게 고쳐 줄 수 있어요?",
            "뭐가 잘못되면 오류를 표시하도록 바꿔 줄 수 있어요?",
            "어떤 환경에서도 실행되게 고쳐 줄 수 있어요?",
            "어느 환경에서나 실행되게 고쳐 줄 수 있어요?",
            "이거 4월로 바꿔 줄 수 있어요?",
            "몇몇 오류를 고쳐 주세요",
            "누구나 읽기 쉽게 바꿔 주세요",
            "몇몇 오류를 고쳐 주실 수 있어요?",
            "누구나 읽기 쉽게 바꿔 주실 수 있나요?",
            "어디서나 보이게 바꿔 줄 수 있어?",
            "누구한테나 보이게 바꿔 주세요",
            "왜곡된 이미지를 고쳐 줄 수 있어요?",
            "왜곡을 제거해 주실 수 있습니까?",
            "누구도 오해하지 않게 바꿔 줄 수 있어요?",
            "언제나처럼 제목을 4월로 바꿔 줄 수 있어요?",
            "누구나에게 보이게 바꿔 주실 수 있나요?",
            "어디서나처럼 열리게 고쳐 줄 수 있어요?",
            "누구에게도요 안 보이게 바꿔 줄 수 있어요?",
            "어디에도 오류가 없도록 고쳐 주실 수 있나요?",
            "누구한테도 안 보이게 바꿔 줄 수 있어요?",
            "제목을 \"어떻게 시작할까\"로 바꿔 주실 수 있어요?",
            "제목의 \"누구\"를 \"담당자\"로 바꿔 줄 수 있어요?",
            "제목을 “왜 지금인가”로 바꿔 줄 수 있어요?",
            "제목을 '무엇을 할까'로 바꿔 줄 수 있어요?",
            "어느새 바뀐 제목을 4월로 되돌려 줄 수 있어요?",
            "어디에서든 열리게 고쳐 줄 수 있어요?",
            "누가 승인했는지 열을 추가해 주실 수 있어요?",
            "어떤 출처를 썼는지 표시해서 바꿔 주실 수 있어요?",
            "제목을 4월로 바꿔 주실 수 있어요?",
            "제목을 4월로 바꿔 주실 수 있나요?",
            "제목을 4월로 바꿔 주실 수 있습니까",
            "제목을 4월로 바꿔 주실 수 있으세요?",
            "제목을 4월로 바꿔 주실 수 있으신가요?",
            "제목을 4월로 바꿔 줄 수 있습니까?",
            "제목을 4월로 바꿔 주실래?",
            "제목을 4월로 바꿔 주시겠어?",
            "이거 안 맞아",
            "이거 안 맞아요",
            "숫자가 안 맞아",
            "합계가 안 맞아",
            "이거 틀렸어",
            "맞지 않아",
            "맞아, 근데 제목을 4월로 바꿔줘",
            "이거 맞아? 제목은 4월로 바꿔줘",
            "제목을 4월로 바꿔",
            "이거 4월로 바꿔",
            "다시 확인해줘",
            "Could you change the title to April?",
            "Could you change the title to April",
            "can you please use the April numbers instead?",
            "Would you mind making the door face north?",
            "Can we make it green?",
            "Please change the title to April.",
            "Change the title to April",
            "The shed should be green.",
            "Why? It should be green",
            "Thanks, but the title should say April.",
            "Which paint did you use? The trim should be white.",
            "Could you switch to version 1.3?",
            "Can we use docs.python.org instead?",
            "Would you mind updating the chart?",
            "Did you use docs.python.org? Use the April release notes instead.",
            "Could you regenerate the chart with April data instead of March?",
            "Could you regenerate the chart with April data instead of March",
            "Could you possibly reformat the table",
            "Thanks\nCould you change the title to April",
            "Which source did you use?\nIt should be the April report.",
            "Which paint did you use\n\nThe trim should be white",
            "Could you list the rows in descending order instead of ascending order?",
            "Please list the rows in descending order instead of ascending order",
            "Could you show the totals in KRW instead of USD?",
            "내림차순으로 보여줄래?",
            "표로 보여줘",
            "Don't include cancelled orders in the totals",
            "Please don't use the March numbers",
            "Thanks, could you change the title to April?",
            "Thank you so much, can you use the April numbers?",
            "Got it, could you make the header bold?",
            "Looks good, but could you change the title to April?",
            "Thanks, but could you change the title to April?",
            "고마워, 제목을 4월로 바꿔줄래?",
            "누가 승인했는지 열을 추가해",
            "언제 수정됐는지 날짜 열을 넣어",
            "어디서 가져왔는지 출처를 표시해",
            "누가 승인했는지 열을 추가해 줘",
            "Could you be more concise in the summary?",
            "Could you be more concise in the summary",
            "Could you be briefer?",
            "Could you have the chart regenerated with April data?",
            "Could you have the chart regenerated with April data",
            "Can we have it sorted by date?",
            "1. Could you change the title to April?",
            "2) Please update the title to April",
            "(1) Could you update April?",
            "Change it to 1.",
            "1. Which source did you use?\n2. Change the title to April.",
            "Please explain why you chose March and update the chart to use April instead",
            "Could you explain why you chose March and update the chart to use April instead?",
            "Tell me which source you used and then switch to the April report",
            "Explain why you chose March and don't include cancelled orders",
            "왜 3월을 썼는지 설명하고 차트를 4월로 바꿔줘",
            "왜 3월을 썼는지 설명하고 차트를 4월로 바꿔",
            "Please explain why you chose March and embed the April chart",
            "Please explain why you chose March and process the April data",
            "Please explain why you chose March and bring the April totals",
            "Please explain why you chose March and then switch to the April report",
            "When you regenerate the chart, use April instead of March.",
            "What I need is the totals grouped by month.",
            "Where you wrote March, put April.",
            "What you wrote is wrong",
            "How you grouped it is wrong",
            "What changed is the title",
            "제목을 4월로 바꿔 줄래?",
            "제목 4월로 바꿔줄 수 있어?",
            "초록색으로 해 주세요",
            "4월로 하면 안 돼?",
            "문은 북쪽으로",
            "왜 파란색이야? 초록색이어야 해",
        ] {
            assert!(corrects(said), "{said:?}");
        }
    }

    #[test]
    fn many_questions_joined_by_and_correct_nothing() {
        let asked = ["Tell me the sources"; 30].join(" and ");
        assert!(!corrects(&asked));
    }

    #[test]
    fn a_change_after_many_questions_joined_by_and_corrects() {
        let asked = ["Tell me the sources"; 25].join(" and ");
        assert!(corrects(&format!("{asked} and update the chart to April")));
    }
}
