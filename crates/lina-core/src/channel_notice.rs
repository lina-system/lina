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
    Reply with that sentence alone. Say that reading stops until the person lifts the hold when a line says so.";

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

/// Whether the channel refused the reader, so that reading stops until the person lifts the hold.
fn held(data: &Value) -> bool {
    data.get("held").and_then(Value::as_bool).unwrap_or(false)
}

/// The message of a `channel_failing` request.
pub(crate) fn failing_request(data: &Value, reference: &str) -> String {
    let hold = if held(data) {
        "\non hold: until the person lifts it"
    } else {
        ""
    };
    format!(
        "reference: {reference}\nchannel: {}\nmachine: {}\ncould not read: {}{hold}",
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

/// The words of a `channel_failing` sentence in `language`: the line with a machine and without one (`{c}` the
/// channel, `{m}` the machine), and the line that follows the code, which is only for a hold.
fn failing_words(language: Language, held: bool) -> (&'static str, &'static str, &'static str) {
    match (language, held) {
        (Language::English, false) => ("{c} on {m} could not be read", "{c} could not be read", ""),
        (Language::English, true) => (
            "{c} on {m} refused the reader",
            "{c} refused the reader",
            " Reading stops until you lift the hold.",
        ),
        (Language::Korean, false) => (
            "{m}에서 {c} 채널을 읽지 못했습니다",
            "{c} 채널을 읽지 못했습니다",
            "",
        ),
        (Language::Korean, true) => (
            "{m}에서 {c} 채널이 읽기를 거부했습니다",
            "{c} 채널이 읽기를 거부했습니다",
            " 보류를 풀 때까지 읽지 않습니다.",
        ),
        (Language::Spanish, false) => ("{c} en {m} no se pudo leer", "{c} no se pudo leer", ""),
        (Language::Spanish, true) => (
            "{c} en {m} rechazó al lector",
            "{c} rechazó al lector",
            " La lectura se detiene hasta que levantes la retención.",
        ),
        (Language::Russian, false) => (
            "{c} на {m} не удалось прочитать",
            "{c} не удалось прочитать",
            "",
        ),
        (Language::Russian, true) => (
            "{c} на {m} отклонил чтение",
            "{c} отклонил чтение",
            " Чтение остановлено, пока вы не снимете блокировку.",
        ),
        (Language::Japanese, false) => (
            "{m}の{c}を読み取れませんでした",
            "{c}を読み取れませんでした",
            "",
        ),
        (Language::Japanese, true) => (
            "{m}の{c}が読み取りを拒否しました",
            "{c}が読み取りを拒否しました",
            "保留を解除するまで読み取りません。",
        ),
    }
}

/// The sentence of a `channel_failing` notice when none was kept, in the language of `reference`. A held one says the
/// channel refused the reader and reading stops until the person lifts the hold.
pub(crate) fn failing_sentence(data: &Value, reference: &str) -> String {
    let (channel, machine, code) = (
        text(data, "channel"),
        text(data, "machine"),
        code_words(data),
    );
    let language = language(reference);
    let (with, without, hold) = failing_words(language, held(data));
    let line = if machine.is_empty() { without } else { with };
    let stop = if language == Language::Japanese {
        "。"
    } else {
        "."
    };
    format!(
        "{}: {code}{stop}{hold}",
        line.replace("{m}", machine).replace("{c}", channel)
    )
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
    fn a_held_notice_says_the_channel_refused_and_reading_stops() {
        let data =
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": true});
        assert_eq!(
            failing_request(&data, ""),
            "reference: \nchannel: talk\nmachine: mac-a\ncould not read: signed out\non hold: until the person lifts it"
        );
        for (reference, want) in [
            (
                "",
                "talk on mac-a refused the reader: signed out. Reading stops until you lift the hold.",
            ),
            (
                "기차표",
                "mac-a에서 talk 채널이 읽기를 거부했습니다: signed out. 보류를 풀 때까지 읽지 않습니다.",
            ),
            (
                "Quiero la casa",
                "talk en mac-a rechazó al lector: signed out. La lectura se detiene hasta que levantes la retención.",
            ),
            (
                "привет",
                "talk на mac-a отклонил чтение: signed out. Чтение остановлено, пока вы не снимете блокировку.",
            ),
            (
                "これは",
                "mac-aのtalkが読み取りを拒否しました: signed out。保留を解除するまで読み取りません。",
            ),
        ] {
            assert_eq!(failing_sentence(&data, reference), want);
        }
        let not_held =
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": false});
        assert!(!failing_request(&not_held, "").contains("on hold"));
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
