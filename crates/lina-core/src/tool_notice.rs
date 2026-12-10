//! Tool notice request and fallback sentence (carries only person-visible facts).

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::voice::checks::{Language, language};

pub(crate) const ASKING: &str = "Write one sentence for the person in the language of the reference. When the \
    reference is empty, write in English. Name the machine, each tool, the day it stopped, and sign in again when a \
    line says to. Reply with that sentence alone.";

struct Stopped {
    tool: String,
    day: Option<String>,
    sign_in: bool,
}

enum Sign {
    None,
    All,
    Some(String),
}

pub(crate) fn field<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn day_of(since: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp(since, 0).map(|t| t.format("%Y-%m-%d").to_string())
}

pub(crate) fn affix(pre: &str, value: &str, post: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        format!("{pre}{value}{post}")
    }
}

pub(crate) fn request(data: &Value, reference: &str) -> String {
    let (machine, tools) = stopped(data);
    let mut lines = vec![
        format!("reference: {reference}"),
        format!("machine: {machine}"),
    ];
    for t in &tools {
        let day = t.day.as_deref().unwrap_or("");
        let extra = if t.sign_in { ", sign in again" } else { "" };
        lines.push(format!("{}: {day}{extra}", t.tool));
    }
    lines.join("\n")
}

pub(crate) fn sentence(data: &Value, reference: &str) -> String {
    let (machine, tools) = stopped(data);
    let lang = language(reference);
    if tools.is_empty() {
        return match lang {
            Language::English => "A tool stopped working.",
            Language::Korean => "도구 작동이 멈췄습니다.",
            Language::Spanish => "Una herramienta dejó de funcionar.",
            Language::Russian => "Инструмент перестал работать.",
            Language::Japanese => "ツールが動いていません。",
        }
        .to_owned();
    }
    let names = tools
        .iter()
        .map(|t| t.tool.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let day = tools
        .iter()
        .filter_map(|t| t.day.as_deref())
        .min()
        .unwrap_or("");
    let tail = lang_tail(lang, &sign_of(&tools));
    let plural = names.contains(", ");
    match lang {
        Language::English => {
            format!(
                "{names}{} stopped working{}{tail}.",
                affix(" on ", &machine, ""),
                affix(" on ", day, "")
            )
        }
        Language::Korean => {
            format!(
                "{}{}{} 작동이 멈췄{tail}.",
                affix("", &machine, "에서 "),
                affix("", day, "부터 "),
                names
            )
        }
        Language::Spanish => {
            let verb = if plural { "dejaron" } else { "dejó" };
            format!(
                "{names}{} {verb} de funcionar{}{tail}.",
                affix(" en ", &machine, ""),
                affix(" el ", day, "")
            )
        }
        Language::Russian => {
            let verb = if plural {
                "перестали"
            } else {
                "перестал"
            };
            format!(
                "{}{names}{} {verb} работать{tail}.",
                affix("С ", day, " "),
                affix(" на ", &machine, "")
            )
        }
        Language::Japanese => {
            format!(
                "{}{names}は{}動いて{tail}。",
                affix("", &machine, "の"),
                affix("", day, "から")
            )
        }
    }
}

fn lang_tail(lang: Language, sign: &Sign) -> String {
    let (none, all, pre, post) = match lang {
        Language::English => ("", ", so sign in again", ", so sign in to ", " again"),
        Language::Korean => (
            "습니다",
            "으니 다시 로그인하세요",
            "으니 ",
            "에 다시 로그인하세요",
        ),
        Language::Spanish => (
            "",
            ", así que inicia sesión de nuevo",
            ", así que inicia sesión en ",
            " de nuevo",
        ),
        Language::Russian => ("", ", войдите снова", ", войдите в ", " снова"),
        Language::Japanese => (
            "いません",
            "いないので、もう一度サインインしてください",
            "いないので、",
            "にもう一度サインインしてください",
        ),
    };
    match sign {
        Sign::None => none.to_owned(),
        Sign::All => all.to_owned(),
        Sign::Some(list) => format!("{pre}{list}{post}"),
    }
}

fn stopped(data: &Value) -> (String, Vec<Stopped>) {
    let machine = field(data, "machine").to_owned();
    let mut tools: Vec<Stopped> = data
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let tool = field(row, "tool");
            (!tool.is_empty()).then(|| Stopped {
                tool: tool.to_owned(),
                day: row.get("since").and_then(Value::as_i64).and_then(day_of),
                sign_in: row.get("kind").and_then(Value::as_str) == Some("no_token"),
            })
        })
        .collect();
    tools.sort_by(|a, b| a.tool.cmp(&b.tool));
    (machine, tools)
}

fn sign_of(tools: &[Stopped]) -> Sign {
    let needing: Vec<&str> = tools
        .iter()
        .filter(|t| t.sign_in)
        .map(|t| t.tool.as_str())
        .collect();
    if needing.is_empty() {
        Sign::None
    } else if needing.len() == tools.len() {
        Sign::All
    } else {
        Sign::Some(needing.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{request, sentence};

    const SINCE: i64 = 1_700_000_000;

    fn data(kind: &str) -> serde_json::Value {
        json!({"machine": "box", "tools": [{"tool": "claude", "kind": kind, "exit_code": 1, "since": SINCE}]})
    }

    #[test]
    fn request_and_sentence_cover_kind_and_language() {
        let asked = request(&data("no_token"), "");
        assert_eq!(
            asked,
            "reference: \nmachine: box\nclaude: 2023-11-14, sign in again"
        );
        for internal in ["exit_code", "no_token", "`"] {
            assert!(!asked.contains(internal));
        }
        let sandbox_req = request(&data("sandbox"), "기차표를 잡아 줘");
        assert_eq!(
            sandbox_req,
            "reference: 기차표를 잡아 줘\nmachine: box\nclaude: 2023-11-14"
        );
        assert!(!sandbox_req.contains("sandbox"));

        let no_day = json!({"machine": "box", "tools": [{"tool": "codex", "kind": "version"}]});
        assert_eq!(sentence(&no_day, ""), "codex on box stopped working.");
        let chk = |k, r, w| assert_eq!(sentence(&data(k), r), w);
        chk(
            "no_token",
            "",
            "claude on box stopped working on 2023-11-14, so sign in again.",
        );
        chk(
            "sandbox",
            "",
            "claude on box stopped working on 2023-11-14.",
        );
        chk(
            "sandbox",
            "기차표",
            "box에서 2023-11-14부터 claude 작동이 멈췄습니다.",
        );
        chk(
            "sandbox",
            "Quiero la casa",
            "claude en box dejó de funcionar el 2023-11-14.",
        );
        chk(
            "sandbox",
            "привет",
            "С 2023-11-14 claude на box перестал работать.",
        );
        chk(
            "sandbox",
            "これは",
            "boxのclaudeは2023-11-14から動いていません。",
        );

        let two = json!({"machine": "box", "tools": [
            {"tool": "codex", "kind": "sandbox", "since": SINCE},
            {"tool": "claude", "kind": "no_token", "since": SINCE}
        ]});
        assert_eq!(
            sentence(&two, ""),
            "claude, codex on box stopped working on 2023-11-14, so sign in to claude again."
        );
        let asked_two = request(&two, "");
        assert!(asked_two.contains("claude: 2023-11-14, sign in again"));
        assert!(asked_two.contains("codex: 2023-11-14"));
        assert!(!asked_two.contains("sandbox"));
    }
}
