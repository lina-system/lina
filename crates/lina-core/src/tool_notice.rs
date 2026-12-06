//! The sentence of a tool notice, and the request that asks for one. The request is the core's own. It is not an
//! agent's system prompt, and it carries only what the person can use.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::voice::checks::{Language, language};

/// What the model is asked. No failure kind, no exit code, no tail.
pub(crate) const ASKING: &str = "Write one sentence for the person in the language of the reference. When the \
    reference is empty, write in English. Name the machine, each tool, the day it stopped, and sign in again when a \
    line says to. Reply with that sentence alone.";

struct Stopped {
    tool: String,
    day: Option<String>,
    /// The proof ended with no token, which is the check that the tool is signed in.
    sign_in: bool,
}

enum Sign {
    None,
    All,
    Some(String),
}

/// The one message of a tool notice's request: the reference, the machine, and each tool's day.
pub(crate) fn request(data: &Value, reference: &str) -> String {
    let (machine, tools) = stopped(data);
    let mut lines = vec![
        format!("reference: {reference}"),
        format!("machine: {machine}"),
    ];
    for tool in &tools {
        let day = tool.day.as_deref().unwrap_or("");
        if tool.sign_in {
            lines.push(format!("{}: {day}, sign in again", tool.tool));
        } else {
            lines.push(format!("{}: {day}", tool.tool));
        }
    }
    lines.join("\n")
}

/// The sentence the read gives when no sentence was kept, in the language of `reference`.
pub(crate) fn sentence(data: &Value, reference: &str) -> String {
    let (machine, tools) = stopped(data);
    let language = language(reference);
    if tools.is_empty() {
        return bare(language).to_owned();
    }
    let names = tools
        .iter()
        .map(|tool| tool.tool.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let day = tools
        .iter()
        .filter_map(|tool| tool.day.as_deref())
        .min()
        .unwrap_or("");
    let sign = sign_of(&tools);
    match language {
        Language::English => english(&names, &machine, day, &sign),
        Language::Korean => korean(&names, &machine, day, &sign),
        Language::Spanish => spanish(&names, &machine, day, &sign),
        Language::Russian => russian(&names, &machine, day, &sign),
        Language::Japanese => japanese(&names, &machine, day, &sign),
    }
}

fn stopped(data: &Value) -> (String, Vec<Stopped>) {
    let machine = data
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut tools = Vec::new();
    let Some(rows) = data.get("tools").and_then(Value::as_array) else {
        return (machine, tools);
    };
    for row in rows {
        let Some(tool) = row.get("tool").and_then(Value::as_str) else {
            continue;
        };
        if tool.is_empty() {
            continue;
        }
        tools.push(Stopped {
            tool: tool.to_owned(),
            day: row.get("since").and_then(Value::as_i64).and_then(day_of),
            sign_in: row.get("kind").and_then(Value::as_str) == Some("no_token"),
        });
    }
    tools.sort_by(|one, other| one.tool.cmp(&other.tool));
    (machine, tools)
}

fn day_of(since: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp(since, 0).map(|time| time.format("%Y-%m-%d").to_string())
}

fn sign_of(tools: &[Stopped]) -> Sign {
    let needing: Vec<&str> = tools
        .iter()
        .filter(|tool| tool.sign_in)
        .map(|tool| tool.tool.as_str())
        .collect();
    if needing.is_empty() {
        Sign::None
    } else if needing.len() == tools.len() {
        Sign::All
    } else {
        Sign::Some(needing.join(", "))
    }
}

fn english(names: &str, machine: &str, day: &str, sign: &Sign) -> String {
    let on = if machine.is_empty() {
        String::new()
    } else {
        format!(" on {machine}")
    };
    let when = if day.is_empty() {
        String::new()
    } else {
        format!(" on {day}")
    };
    let tail = match sign {
        Sign::None => String::new(),
        Sign::All => ", so sign in again".to_owned(),
        Sign::Some(tools) => format!(", so sign in to {tools} again"),
    };
    format!("{names}{on} stopped working{when}{tail}.")
}

fn korean(names: &str, machine: &str, day: &str, sign: &Sign) -> String {
    let place = if machine.is_empty() {
        String::new()
    } else {
        format!("{machine}에서 ")
    };
    let when = if day.is_empty() {
        String::new()
    } else {
        format!("{day}부터 ")
    };
    match sign {
        Sign::None => format!("{place}{when}{names} 작동이 멈췄습니다."),
        Sign::All => format!("{place}{when}{names} 작동이 멈췄으니 다시 로그인하세요."),
        Sign::Some(tools) => {
            format!("{place}{when}{names} 작동이 멈췄으니 {tools}에 다시 로그인하세요.")
        }
    }
}

fn spanish(names: &str, machine: &str, day: &str, sign: &Sign) -> String {
    let verb = if names.contains(", ") {
        "dejaron"
    } else {
        "dejó"
    };
    let when = if day.is_empty() {
        String::new()
    } else {
        format!(" el {day}")
    };
    let tail = match sign {
        Sign::None => String::new(),
        Sign::All => ", así que inicia sesión de nuevo".to_owned(),
        Sign::Some(tools) => format!(", así que inicia sesión en {tools} de nuevo"),
    };
    let en = if machine.is_empty() {
        String::new()
    } else {
        format!(" en {machine}")
    };
    format!("{names}{en} {verb} de funcionar{when}{tail}.")
}

fn russian(names: &str, machine: &str, day: &str, sign: &Sign) -> String {
    let place = if machine.is_empty() {
        String::new()
    } else {
        format!(" на {machine}")
    };
    let verb = if names.contains(", ") {
        "перестали"
    } else {
        "перестал"
    };
    let when = if day.is_empty() {
        String::new()
    } else {
        format!("С {day} ")
    };
    let tail = match sign {
        Sign::None => String::new(),
        Sign::All => ", войдите снова".to_owned(),
        Sign::Some(tools) => format!(", войдите в {tools} снова"),
    };
    format!("{when}{names}{place} {verb} работать{tail}.")
}

fn japanese(names: &str, machine: &str, day: &str, sign: &Sign) -> String {
    let place = if machine.is_empty() {
        String::new()
    } else {
        format!("{machine}の")
    };
    let when = if day.is_empty() {
        String::new()
    } else {
        format!("{day}から")
    };
    match sign {
        Sign::None => format!("{place}{names}は{when}動いていません。"),
        Sign::All => {
            format!("{place}{names}は{when}動いていないので、もう一度サインインしてください。")
        }
        Sign::Some(tools) => {
            format!(
                "{place}{names}は{when}動いていないので、{tools}にもう一度サインインしてください。"
            )
        }
    }
}

fn bare(language: Language) -> &'static str {
    match language {
        Language::English => "A tool stopped working.",
        Language::Korean => "도구 작동이 멈췄습니다.",
        Language::Spanish => "Una herramienta dejó de funcionar.",
        Language::Russian => "Инструмент перестал работать.",
        Language::Japanese => "ツールが動いていません。",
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
    fn the_request_names_the_day_and_a_sign_in_and_nothing_internal() {
        let asked = request(&data("no_token"), "");
        assert_eq!(
            asked,
            "reference: \nmachine: box\nclaude: 2023-11-14, sign in again"
        );
        assert!(!asked.contains("exit_code"));
        assert!(!asked.contains("no_token"));
        assert!(!asked.contains('`'));
    }

    #[test]
    fn a_sandbox_failure_asks_for_no_sign_in_and_does_not_name_the_sandbox() {
        let asked = request(&data("sandbox"), "기차표를 잡아 줘");
        assert_eq!(
            asked,
            "reference: 기차표를 잡아 줘\nmachine: box\nclaude: 2023-11-14"
        );
        assert!(!asked.contains("sandbox"));
    }

    #[test]
    fn the_core_sentence_is_the_day_and_a_sign_in_only_for_a_missing_token() {
        assert_eq!(
            sentence(&data("no_token"), ""),
            "claude on box stopped working on 2023-11-14, so sign in again."
        );
        assert_eq!(
            sentence(&data("sandbox"), ""),
            "claude on box stopped working on 2023-11-14."
        );
        assert_eq!(
            sentence(
                &json!({"machine": "box", "tools": [{"tool": "codex", "kind": "version"}]}),
                ""
            ),
            "codex on box stopped working."
        );
    }

    #[test]
    fn the_core_sentence_follows_the_reference_language() {
        let stopped = data("sandbox");
        assert_eq!(
            sentence(&stopped, "기차표"),
            "box에서 2023-11-14부터 claude 작동이 멈췄습니다."
        );
        assert_eq!(
            sentence(&stopped, "Quiero la casa"),
            "claude en box dejó de funcionar el 2023-11-14."
        );
        assert_eq!(
            sentence(&stopped, "привет"),
            "С 2023-11-14 claude на box перестал работать."
        );
        assert_eq!(
            sentence(&stopped, "これは"),
            "boxのclaudeは2023-11-14から動いていません。"
        );
    }

    #[test]
    fn one_poll_of_two_tools_names_both_and_the_sign_in_only_where_it_applies() {
        let data = json!({"machine": "box", "tools": [
            {"tool": "codex", "kind": "sandbox", "since": SINCE},
            {"tool": "claude", "kind": "no_token", "since": SINCE}
        ]});
        assert_eq!(
            sentence(&data, ""),
            "claude, codex on box stopped working on 2023-11-14, so sign in to claude again."
        );
        let asked = request(&data, "");
        assert!(asked.contains("claude: 2023-11-14, sign in again"));
        assert!(asked.contains("codex: 2023-11-14"));
        assert!(!asked.contains("sandbox"));
    }
}
