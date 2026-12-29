// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `/stop` and `/goals`, which the bridge carries out over the core's app routes as the terminal does.

use crate::json::Json;
use crate::words::{Language, Words};

/// The one agent of this release, which the terminal client names too.
pub const AGENT: &str = "lina";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Stop,
    Goals,
}

impl Command {
    pub fn read(text: &str) -> Option<Self> {
        match name(text) {
            "/stop" => Some(Self::Stop),
            "/goals" => Some(Self::Goals),
            _ => None,
        }
    }
}

/// The first word, without the name of the bot that Telegram can add.
pub fn name(text: &str) -> &str {
    let word = text.split_whitespace().next().unwrap_or_default();
    word.split_once('@').map_or(word, |(name, _)| name)
}

/// The newest message that still waits for its reply. Naming it keeps a repeated stop from ending a newer reply.
pub fn pending(history: &Json) -> Option<&str> {
    let messages = history.get("messages").as_list()?.iter().rev();
    messages
        .filter(|message| matches!(message.get("state").as_str(), Some("queued" | "running")))
        .find_map(|message| message.get("id").as_str())
}

pub fn goals(body: &Json, words: Words) -> String {
    let items = body.get("items").as_list().unwrap_or_default();
    if items.is_empty() {
        return words
            .pick("진행 중인 목표가 없어요.", "No active goals.")
            .to_owned();
    }
    let lines: Vec<_> = items.iter().map(|item| goal(item, words)).collect();
    lines.join("\n")
}

fn goal(item: &Json, words: Words) -> String {
    let title = item.get("title").as_str().unwrap_or_default();
    let state = item.get("state").as_str().unwrap_or_default();
    let count = |name| match item.get("goal").get(name).as_u64() {
        Some(count) => count.to_string(),
        None => "?".into(),
    };
    let (verified, planned) = (count("tasks_verified"), count("tasks_planned"));
    match words.language {
        Language::Korean => {
            let state = match state {
                "not_started" => "예정",
                "running" => "진행 중",
                "waiting" => "대기",
                "stuck" => "문제 생김",
                other => other,
            };
            format!("- {title} [{state}] {planned}단계 중 {verified}단계 확인")
        }
        Language::English => format!("- {title} [{state}] {verified}/{planned} steps verified"),
    }
}

/// Every byte that could end a part of an address or change its meaning is written as `%XX`.
pub fn encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte.into());
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
