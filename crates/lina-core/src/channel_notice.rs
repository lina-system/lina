//! The notices of a channel source (lina#1876): one for a failed pass of a channel on a machine, one for a silence of a
//! day. The goal driver's pass writes them ([`channel_notices`]); intake only records the passes. Their sentence is
//! asked and built like a tool notice's: the core's own prompt and only what the person can use.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::store::{AgentId, Store};
use crate::turn;
use crate::voice::checks::{Language, language};
use crate::work::{self, Notice};

/// What the model is asked. No code as the store holds it, no exit code.
pub(crate) const ASKING: &str = "Write one sentence for the person in the language of the reference. When the \
    reference is empty, write in English. Name the channel, the machine when a line names one, and what happened. \
    Reply with that sentence alone.";

/// What the store says is due at `now`, as (kind, data) rows, each marked as told by the same call.
const DUE: &str = "SELECT kind, data FROM channel.notices_due($1::text::timestamptz)";

/// Writes the notices due at `now` for the person's LINA agent. With none set it does nothing, so nothing is marked
/// told. An error is reported.
pub async fn channel_notices(store: &Store, now: DateTime<Utc>) {
    if let Err(error) = write(store, now).await {
        turn::report(&error);
    }
}

async fn write(store: &Store, now: DateTime<Utc>) -> Result<(), crate::store::StoreError> {
    let person = store
        .shared(async |transaction| work::person(transaction).await)
        .await?;
    let Some(lina) = person.lina_agent.map(AgentId::new) else {
        return Ok(());
    };
    store
        .shared(async |transaction| {
            let now = now.to_rfc3339();
            for row in transaction.query(DUE, &[&now]).await? {
                let (kind, data): (String, Value) = (row.get(0), row.get(1));
                let notice = if kind == "channel_failing" {
                    Notice::ChannelFailing(&data)
                } else {
                    Notice::ChannelSilent(&data)
                };
                work::notice_add(transaction, &lina, notice, None).await?;
            }
            Ok(())
        })
        .await
}

fn text<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The code as words: `no_access` is `no access`.
fn code_words(data: &Value) -> String {
    text(data, "code").replace('_', " ")
}

fn day(data: &Value) -> String {
    data.get("since")
        .and_then(Value::as_i64)
        .and_then(|since| DateTime::<Utc>::from_timestamp(since, 0))
        .map_or_else(String::new, |time| time.format("%Y-%m-%d").to_string())
}

/// The message of a `channel_failing` request.
pub(crate) fn failing_request(data: &Value, reference: &str) -> String {
    format!(
        "reference: {reference}\nchannel: {}\nmachine: {}\ncould not read: {}",
        text(data, "channel"),
        text(data, "machine"),
        code_words(data)
    )
}

/// The message of a `channel_silent` request.
pub(crate) fn silent_request(data: &Value, reference: &str) -> String {
    format!(
        "reference: {reference}\nchannel: {}\nnot read since: {}",
        text(data, "channel"),
        day(data)
    )
}

/// The sentence of a `channel_failing` notice when none was kept, in the language of `reference`.
pub(crate) fn failing_sentence(data: &Value, reference: &str) -> String {
    let (channel, machine, code) = (
        text(data, "channel"),
        text(data, "machine"),
        code_words(data),
    );
    let at = |with: &str, without: &str| {
        if machine.is_empty() { without } else { with }.replace("{m}", machine)
    };
    let line = match language(reference) {
        Language::English => at("{c} on {m} could not be read", "{c} could not be read"),
        Language::Korean => at(
            "{m}에서 {c} 채널을 읽지 못했습니다",
            "{c} 채널을 읽지 못했습니다",
        ),
        Language::Spanish => at("{c} en {m} no se pudo leer", "{c} no se pudo leer"),
        Language::Russian => at(
            "{c} на {m} не удалось прочитать",
            "{c} не удалось прочитать",
        ),
        Language::Japanese => at(
            "{m}の{c}を読み取れませんでした",
            "{c}を読み取れませんでした",
        ),
    };
    let stop = if language(reference) == Language::Japanese {
        "。"
    } else {
        "."
    };
    format!("{}: {code}{stop}", line.replace("{c}", channel))
}

/// The sentence of a `channel_silent` notice when none was kept, in the language of `reference`.
pub(crate) fn silent_sentence(data: &Value, reference: &str) -> String {
    let (channel, day) = (text(data, "channel"), day(data));
    match language(reference) {
        Language::English => format!("{channel} has not been read since {day}."),
        Language::Korean => format!("{day}부터 {channel} 채널을 읽지 못했습니다."),
        Language::Spanish => format!("{channel} no se lee desde el {day}."),
        Language::Russian => format!("{channel} не читался с {day}."),
        Language::Japanese => format!("{channel}は{day}から読み取られていません。"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{failing_request, failing_sentence, silent_request, silent_sentence};

    const SINCE: i64 = 1_700_000_000;

    fn failing() -> serde_json::Value {
        json!({"channel": "talk", "machine": "mac-a", "code": "no_access"})
    }

    fn silent() -> serde_json::Value {
        json!({"channel": "talk", "since": SINCE})
    }

    #[test]
    fn the_requests_carry_the_data_as_words_and_nothing_internal() {
        let asked = failing_request(&failing(), "");
        assert_eq!(
            asked,
            "reference: \nchannel: talk\nmachine: mac-a\ncould not read: no access"
        );
        assert!(!asked.contains('_'));
        assert_eq!(
            silent_request(&silent(), "기차표"),
            "reference: 기차표\nchannel: talk\nnot read since: 2023-11-14"
        );
    }

    #[test]
    fn the_failing_sentence_follows_the_reference_language() {
        let data = failing();
        for (reference, want) in [
            ("", "talk on mac-a could not be read: no access."),
            (
                "기차표",
                "mac-a에서 talk 채널을 읽지 못했습니다: no access.",
            ),
            (
                "Quiero la casa",
                "talk en mac-a no se pudo leer: no access.",
            ),
            ("привет", "talk на mac-a не удалось прочитать: no access."),
            ("これは", "mac-aのtalkを読み取れませんでした: no access。"),
        ] {
            assert_eq!(failing_sentence(&data, reference), want);
        }
    }

    #[test]
    fn the_failing_sentence_leaves_out_a_machine_it_does_not_name() {
        let data = json!({"channel": "talk", "code": "no_access"});
        assert_eq!(
            failing_sentence(&data, ""),
            "talk could not be read: no access."
        );
    }

    #[test]
    fn the_silent_sentence_follows_the_reference_language() {
        let data = silent();
        for (reference, want) in [
            ("", "talk has not been read since 2023-11-14."),
            ("기차표", "2023-11-14부터 talk 채널을 읽지 못했습니다."),
            ("Quiero la casa", "talk no se lee desde el 2023-11-14."),
            ("привет", "talk не читался с 2023-11-14."),
            ("これは", "talkは2023-11-14から読み取られていません。"),
        ] {
            assert_eq!(silent_sentence(&data, reference), want);
        }
    }
}
