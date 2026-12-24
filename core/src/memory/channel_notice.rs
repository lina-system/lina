//! Channel source notices (lina#1876): failing pass and day-long silence.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::goals::cards;
use crate::store::{self, Store, StoreError, Transaction};
use crate::talk::tool_notice::{affix, day_of, field};
use crate::talk::{self, Notice};
use crate::voice::checks::{Language, language};

pub(crate) const ASKING: &str = "Write one sentence for the person in the language of the reference. When the \
    reference is empty, write in English. Name the channel, the machine when a line names one, and what happened. \
    Reply with that sentence alone. Say that reading stops until the person lifts the hold when a line says so.";

const DUE: &str = "SELECT kind, data FROM memory.channel_notices_due($1::text::timestamptz)";
const FAILED: &str =
    "SELECT channel, node, failing_since, worked, recovered FROM memory.channel_refusals()";
/// The refusals that say an account's sign-in stopped working. A grant, a challenge and a limit say something else.
const SIGN_IN: &[&str] = &["sign_in_refused", "signed_out"];

/// Writes due channel notices for the person's LINA agent (no-op if unset so nothing is marked told).
pub async fn channel_notices(store: &Store, now: DateTime<Utc>) {
    if let Err(error) = write(store, now).await {
        store::report(&error);
    }
}

async fn write(store: &Store, now: DateTime<Utc>) -> Result<(), store::StoreError> {
    let Some(lina) = store.shared(async |tx| cards::keeper(tx).await).await? else {
        return Ok(());
    };
    store
        .shared(async |tx| {
            let now = now.to_rfc3339();
            for row in tx.query(DUE, &[&now]).await? {
                let (kind, data): (String, Value) = (row.get(0), row.get(1));
                let notice = if kind == "channel_failing" {
                    Notice::ChannelFailing(&data)
                } else {
                    Notice::ChannelSilent(&data)
                };
                talk::notice_add(tx, &lina, notice, None).await?;
            }
            Ok(())
        })
        .await
}

/// A channel source that failed at least once.
pub(crate) struct FailedSource {
    pub channel: String,
    pub node: String,
    /// The first failed pass after it last worked. It names the failure.
    pub failing_since: SystemTime,
    /// It had a good pass at some time.
    pub worked: bool,
    /// A good pass came after the last failed one.
    pub recovered: bool,
}

pub(crate) async fn failed_sources(tx: &Transaction<'_>) -> Result<Vec<FailedSource>, StoreError> {
    let rows = tx.query(FAILED, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| FailedSource {
            channel: row.get(0),
            node: row.get(1),
            failing_since: row.get(2),
            worked: row.get(3),
            recovered: row.get(4),
        })
        .collect())
}

/// Whether the data of a `channel_failing` notice says that the account refused the sign-in.
pub(crate) fn refused_sign_in(data: &Value) -> bool {
    held(data) && SIGN_IN.contains(&field(data, "code"))
}

fn code_words(data: &Value) -> String {
    field(data, "code").replace('_', " ")
}

fn day(data: &Value) -> String {
    data.get("since")
        .and_then(Value::as_i64)
        .and_then(day_of)
        .unwrap_or_default()
}

fn held(data: &Value) -> bool {
    data.get("held").and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn failing_request(data: &Value, reference: &str) -> String {
    let hold = if held(data) {
        "\non hold: until the person lifts it"
    } else {
        ""
    };
    format!(
        "reference: {reference}\nchannel: {}\nmachine: {}\ncould not read: {}{hold}",
        field(data, "channel"),
        field(data, "machine"),
        code_words(data)
    )
}

pub(crate) fn silent_request(data: &Value, reference: &str) -> String {
    format!(
        "reference: {reference}\nchannel: {}\nnot read since: {}",
        field(data, "channel"),
        day(data)
    )
}

pub(crate) fn failing_sentence(data: &Value, reference: &str) -> String {
    let (ch, m, code, is_held) = (
        field(data, "channel"),
        field(data, "machine"),
        code_words(data),
        held(data),
    );
    let pick = |no, yes| if is_held { yes } else { no };
    let (subj, verb, tail) = match language(reference) {
        Language::English => (
            format!("{ch}{}", affix(" on ", m, "")),
            pick(" could not be read", " refused the reader"),
            pick(".", ". Reading stops until you lift the hold."),
        ),
        Language::Korean => (
            format!("{}{ch} 채널", affix("", m, "에서 ")),
            pick("을 읽지 못했습니다", "이 읽기를 거부했습니다"),
            pick(".", ". 보류를 풀 때까지 읽지 않습니다."),
        ),
        Language::Spanish => (
            format!("{ch}{}", affix(" en ", m, "")),
            pick(" no se pudo leer", " rechazó al lector"),
            pick(
                ".",
                ". La lectura se detiene hasta que levantes la retención.",
            ),
        ),
        Language::Russian => (
            format!("{ch}{}", affix(" на ", m, "")),
            pick(" не удалось прочитать", " отклонил чтение"),
            pick(".", ". Чтение остановлено, пока вы не снимете блокировку."),
        ),
        Language::Japanese => (
            format!("{}{ch}", affix("", m, "の")),
            pick("を読み取れませんでした", "が読み取りを拒否しました"),
            pick("。", "。保留を解除するまで読み取りません。"),
        ),
    };
    format!("{subj}{verb}: {code}{tail}")
}

pub(crate) fn silent_sentence(data: &Value, reference: &str) -> String {
    let (channel, day) = (field(data, "channel"), day(data));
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

    #[test]
    fn requests_and_sentences_follow_reference_language_and_hold() {
        let failing = json!({"channel": "talk", "machine": "mac-a", "code": "no_access"});
        let silent = json!({"channel": "talk", "since": SINCE});
        let held =
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": true});
        let not_held =
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": false});

        let asked = failing_request(&failing, "");
        assert_eq!(
            asked,
            "reference: \nchannel: talk\nmachine: mac-a\ncould not read: no access"
        );
        assert!(!asked.contains('_'));
        assert_eq!(
            silent_request(&silent, "기차표"),
            "reference: 기차표\nchannel: talk\nnot read since: 2023-11-14"
        );
        assert_eq!(
            failing_request(&held, ""),
            "reference: \nchannel: talk\nmachine: mac-a\ncould not read: signed out\non hold: until the person lifts it"
        );
        assert!(!failing_request(&not_held, "").contains("on hold"));
        assert_eq!(
            failing_sentence(&json!({"channel": "talk", "code": "no_access"}), ""),
            "talk could not be read: no access."
        );

        for (r, fail, hold, sil) in [
            (
                "",
                "talk on mac-a could not be read: no access.",
                "talk on mac-a refused the reader: signed out. Reading stops until you lift the hold.",
                "talk has not been read since 2023-11-14.",
            ),
            (
                "기차표",
                "mac-a에서 talk 채널을 읽지 못했습니다: no access.",
                "mac-a에서 talk 채널이 읽기를 거부했습니다: signed out. 보류를 풀 때까지 읽지 않습니다.",
                "2023-11-14부터 talk 채널을 읽지 못했습니다.",
            ),
            (
                "Quiero la casa",
                "talk en mac-a no se pudo leer: no access.",
                "talk en mac-a rechazó al lector: signed out. La lectura se detiene hasta que levantes la retención.",
                "talk no se lee desde el 2023-11-14.",
            ),
            (
                "привет",
                "talk на mac-a не удалось прочитать: no access.",
                "talk на mac-a отклонил чтение: signed out. Чтение остановлено, пока вы не снимете блокировку.",
                "talk не читался с 2023-11-14.",
            ),
            (
                "これは",
                "mac-aのtalkを読み取れませんでした: no access。",
                "mac-aのtalkが読み取りを拒否しました: signed out。保留を解除するまで読み取りません。",
                "talkは2023-11-14から読み取られていません。",
            ),
        ] {
            assert_eq!(failing_sentence(&failing, r), fail);
            assert_eq!(failing_sentence(&held, r), hold);
            assert_eq!(silent_sentence(&silent, r), sil);
        }
    }
}
