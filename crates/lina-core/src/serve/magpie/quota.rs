//! The accounts of magpie's quota cards, and the quota view made from them: per service its accounts, and each
//! account's quota windows. The core keeps no quota history, so no window has a burn rate and none warns.

use chrono::DateTime;
use serde_json::{Value, json};

use super::{digest, rows, text};

/// The services in the order the view lists them, each with the provider names that belong to it.
const SERVICES: [(&str, &[&str]); 6] = [
    ("OpenAI", &["openai", "codex", "chatgpt"]),
    ("Claude", &["claude", "anthropic"]),
    ("Grok", &["grok", "xai"]),
    ("Gemini", &["gemini"]),
    ("Antigravity", &["antigravity"]),
    ("Cursor", &["cursor"]),
];

/// A provider named exactly, so `google-antigravity` stays Antigravity while `google` is a Gemini API key.
const GOOGLE: &str = "google";

/// A service's total is read by this window when it has no weekly or monthly one: Antigravity by its Gemini 7-day
/// window, Cursor by its month's Total (lina#662).
const MAIN_WINDOW: [(&str, &str); 2] = [
    ("Antigravity", "custom:Gemini · 7 days"),
    ("Cursor", "custom:Total"),
];

const FIVE_HOURS: &str = "5 hours";

/// One quota window of an account, as a share used.
pub(super) struct Window {
    /// `weekly`, `monthly`, `fiveHour`, or `custom:<label>`.
    pub(super) key: String,
    pub(super) percent: f64,
    pub(super) reset: Option<f64>,
    /// A five-hour window, magpie's own or a model's: it stops a model but is never shown (lina#654).
    pub(super) short: bool,
}

/// An account of one of magpie's quota cards.
pub(super) struct Account {
    pub(super) provider: String,
    pub(super) id: String,
    pub(super) plan: String,
    /// Weekly, then monthly, then the rest in magpie's order.
    pub(super) windows: Vec<Window>,
}

/// The cards of a quota list as accounts. A key's balance has no window, so only `balances` keeps it.
pub(super) fn accounts(data: &Value, balances: bool) -> Vec<Account> {
    rows(data, "data")
        .filter(|card| balances || card["kind"] != "balance")
        .map(account)
        .collect()
}

fn account(card: &Value) -> Account {
    let provider = card["provider"].as_str().unwrap_or_default();
    let mut windows: Vec<Window> = Vec::new();
    for window in rows(card, "windows") {
        let Some(name) = text(window, "name") else {
            continue;
        };
        // A text, an unlimited window and a balance are no share.
        if truthy(&window["text"]) || truthy(&window["unlimited"]) || !window["balance"].is_null() {
            continue;
        }
        let percent = window["used"].as_f64().or_else(|| {
            window["remaining"]
                .as_f64()
                .map(|remaining| 100.0 - remaining)
        });
        let Some(percent) = percent else { continue };
        // The first window of a name magpie gives a field of its own keeps it; a later one is a custom one.
        let field = match name.trim().to_lowercase().as_str() {
            FIVE_HOURS => Some("fiveHour"),
            "7 days" => Some("weekly"),
            "30 days" | "month" => Some("monthly"),
            _ => None,
        };
        let key = match field {
            Some(field) if !windows.iter().any(|held| held.key == field) => field.to_owned(),
            _ => format!("custom:{name}"),
        };
        windows.push(Window {
            short: key == "fiveHour" || five_hours(name),
            key,
            percent,
            reset: reset_time(&window["resetsAt"]),
        });
    }
    windows.sort_by_key(|window| match window.key.as_str() {
        "weekly" => 0,
        "monthly" => 1,
        _ => 2,
    });
    Account {
        provider: provider.to_owned(),
        id: digest(&format!(
            "magpie:{provider}:{}",
            card["name"].as_str().unwrap_or_default()
        )),
        plan: text(card, "plan").unwrap_or_default().to_owned(),
        windows,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

fn five_hours(label: &str) -> bool {
    label
        .split('·')
        .any(|part| part.trim().to_lowercase() == FIVE_HOURS)
}

/// A reset time as seconds since the epoch: seconds or milliseconds as a number, or an ISO time.
pub(super) fn reset_time(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => {
            let number = number.as_f64()?;
            if number > 1e11 {
                Some(number / 1000.0)
            } else {
                (number > 0.0).then_some(number)
            }
        }
        Value::String(time) => DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|time| time.timestamp() as f64),
        _ => None,
    }
}

fn service_of(provider: &str) -> String {
    let lower = provider.to_lowercase();
    if lower == GOOGLE {
        return "Gemini".to_owned();
    }
    SERVICES
        .iter()
        .find(|(_, names)| names.iter().any(|name| lower.contains(name)))
        .map_or_else(|| provider.to_owned(), |(service, _)| (*service).to_owned())
}

/// The window a service's total is read by.
fn main_window<'a>(service: &str, windows: &'a [Window]) -> Option<&'a Window> {
    let find = |key: &str| {
        windows
            .iter()
            .find(|window| window.key == key && !window.short)
    };
    match MAIN_WINDOW.iter().find(|(name, _)| *name == service) {
        Some((_, key)) => find(key),
        None => find("weekly").or_else(|| find("monthly")),
    }
}

/// `{quota, missing, errors}`: the services with their accounts, in a fixed order, and the services magpie holds no
/// account for.
pub(super) fn view(data: &Value) -> Value {
    let mut groups: Vec<(String, Vec<Account>)> = Vec::new();
    for account in accounts(data, false) {
        let service = service_of(&account.provider);
        match groups.iter_mut().find(|(name, _)| *name == service) {
            Some((_, group)) => group.push(account),
            None => groups.push((service, vec![account])),
        }
    }
    let position = |name: &str| SERVICES.iter().position(|(service, _)| *service == name);
    let missing: Vec<&str> = SERVICES
        .iter()
        .map(|(service, _)| *service)
        .filter(|service| !groups.iter().any(|(name, _)| name == service))
        .collect();
    groups.sort_by(|(a, _), (b, _)| {
        (position(a).unwrap_or(SERVICES.len()), a).cmp(&(position(b).unwrap_or(SERVICES.len()), b))
    });
    let quota: Vec<Value> = groups
        .iter()
        .map(|(service, accounts)| service_view(service, accounts))
        .collect();
    json!({"quota": quota, "missing": missing, "errors": []})
}

fn service_view(service: &str, accounts: &[Account]) -> Value {
    let mains: Vec<f64> = accounts
        .iter()
        .filter_map(|account| main_window(service, &account.windows).map(|main| main.percent))
        .collect();
    let percent = (!mains.is_empty()).then(|| mains.iter().sum::<f64>() / mains.len() as f64);
    let accounts: Vec<Value> = accounts
        .iter()
        .enumerate()
        .map(|(index, account)| {
            let windows: Vec<Value> = account
                .windows
                .iter()
                .filter(|window| !window.short)
                .map(|window| {
                    json!({
                        "key": window.key,
                        "percent": window.percent,
                        "left": (100.0 - window.percent).clamp(0.0, 100.0),
                        "resetAt": window.reset,
                        "ratePerHour": null,
                        "warn": false,
                    })
                })
                .collect();
            json!({
                "id": account.id,
                "number": index + 1,
                "plan": account.plan,
                "paused": false,
                "active": false,
                "state": "ok",
                "unavailable": account.windows.is_empty(),
                "windows": windows,
                "mainWindow": main_window(service, &account.windows).map(|main| &main.key),
                "warn": false,
            })
        })
        .collect();
    json!({"service": service, "percent": percent, "ratePerHour": null, "accounts": accounts})
}
