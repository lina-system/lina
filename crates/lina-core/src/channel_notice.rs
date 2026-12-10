//! Channel source notices (lina#1876): failing pass and day-long silence.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::store::{self, AgentId, Store};
use crate::tool_notice::{affix, day_of, field};
use crate::voice::checks::{Language, language};
use crate::work::{self, Notice};

pub(crate) const ASKING: &str = "Write one sentence for the person in the language of the reference. When the \
    reference is empty, write in English. Name the channel, the machine when a line names one, and what happened. \
    Reply with that sentence alone. Say that reading stops until the person lifts the hold when a line says so.";

const DUE: &str = "SELECT kind, data FROM channel.notices_due($1::text::timestamptz)";

/// Writes due channel notices for the person's LINA agent (no-op if unset so nothing is marked told).
pub async fn channel_notices(store: &Store, now: DateTime<Utc>) {
    if let Err(error) = write(store, now).await {
        store::report(&error);
    }
}

async fn write(store: &Store, now: DateTime<Utc>) -> Result<(), store::StoreError> {
    let person = store.shared(async |tx| work::person(tx).await).await?;
    let Some(lina) = person.lina_agent.map(AgentId::new) else {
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
                work::notice_add(tx, &lina, notice, None).await?;
            }
            Ok(())
        })
        .await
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
    match (language(reference), is_held) {
        (Language::English, false) => {
            format!("{ch}{} could not be read: {code}.", affix(" on ", m, ""))
        }
        (Language::English, true) => format!(
            "{ch}{} refused the reader: {code}. Reading stops until you lift the hold.",
            affix(" on ", m, "")
        ),
        (Language::Korean, false) => format!(
            "{}{ch} 채널을 읽지 못했습니다: {code}.",
            affix("", m, "에서 ")
        ),
        (Language::Korean, true) => format!(
            "{}{ch} 채널이 읽기를 거부했습니다: {code}. 보류를 풀 때까지 읽지 않습니다.",
            affix("", m, "에서 ")
        ),
        (Language::Spanish, false) => {
            format!("{ch}{} no se pudo leer: {code}.", affix(" en ", m, ""))
        }
        (Language::Spanish, true) => format!(
            "{ch}{} rechazó al lector: {code}. La lectura se detiene hasta que levantes la retención.",
            affix(" en ", m, "")
        ),
        (Language::Russian, false) => {
            format!("{ch}{} не удалось прочитать: {code}.", affix(" на ", m, ""))
        }
        (Language::Russian, true) => format!(
            "{ch}{} отклонил чтение: {code}. Чтение остановлено, пока вы не снимете блокировку.",
            affix(" на ", m, "")
        ),
        (Language::Japanese, false) => {
            format!("{}{ch}を読み取れませんでした: {code}。", affix("", m, "の"))
        }
        (Language::Japanese, true) => format!(
            "{}{ch}が読み取りを拒否しました: {code}。保留を解除するまで読み取りません。",
            affix("", m, "の")
        ),
    }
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

        let fail = |r, w| assert_eq!(failing_sentence(&failing, r), w);
        fail("", "talk on mac-a could not be read: no access.");
        fail(
            "기차표",
            "mac-a에서 talk 채널을 읽지 못했습니다: no access.",
        );
        fail(
            "Quiero la casa",
            "talk en mac-a no se pudo leer: no access.",
        );
        fail("привет", "talk на mac-a не удалось прочитать: no access.");
        fail("これは", "mac-aのtalkを読み取れませんでした: no access。");

        let hold = |r, w| assert_eq!(failing_sentence(&held, r), w);
        hold(
            "",
            "talk on mac-a refused the reader: signed out. Reading stops until you lift the hold.",
        );
        hold(
            "기차표",
            "mac-a에서 talk 채널이 읽기를 거부했습니다: signed out. 보류를 풀 때까지 읽지 않습니다.",
        );
        hold(
            "Quiero la casa",
            "talk en mac-a rechazó al lector: signed out. La lectura se detiene hasta que levantes la retención.",
        );
        hold(
            "привет",
            "talk на mac-a отклонил чтение: signed out. Чтение остановлено, пока вы не снимете блокировку.",
        );
        hold(
            "これは",
            "mac-aのtalkが読み取りを拒否しました: signed out。保留を解除するまで読み取りません。",
        );

        let sil = |r, w| assert_eq!(silent_sentence(&silent, r), w);
        sil("", "talk has not been read since 2023-11-14.");
        sil("기차표", "2023-11-14부터 talk 채널을 읽지 못했습니다.");
        sil("Quiero la casa", "talk no se lee desde el 2023-11-14.");
        sil("привет", "talk не читался с 2023-11-14.");
        sil("これは", "talkは2023-11-14から読み取られていません。");
    }
}
