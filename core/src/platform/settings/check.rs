//! Settings schema validation against `contracts/openapi/platform.yaml`.

use serde_json::Value;

use crate::goals::spend::Caps;
use crate::settings::{BUILT_IN_RUNNER, PRIOR_RUNNER};
const ACCESS: &[&str] = &["read-only", "workspace-write", "full"];
const SECRETS: &[&str] = &["key", "token", "secret", "password"];

enum Shape {
    Bool,
    Whole(Option<i64>),
    Between(i64, i64),
    Text,
    Filled,
    CalendarId,
    Http,
    Word(&'static [&'static str]),
    Last,
    Clock,
    /// A folder named from the root, so it means the same to every program that reads it.
    Folder,
    List(&'static Shape, Option<usize>),
    /// Arbitrary user keys; unlike `Fields`, keys here are names (e.g. a node or tool named `monkey`), not credential fields.
    Names(&'static Shape, Option<usize>),
    Fields(&'static Object),
    /// Open-schema value: any JSON shape, still rejecting `kept_out` keys in nested objects.
    Any,
}

struct Object {
    closed: bool,
    required: &'static [&'static str],
    fields: &'static [(&'static str, Shape)],
}

macro_rules! obj {
    ($closed:expr, [$($req:expr),*], [$($k:expr => $v:expr),* $(,)?]) => {
        Object { closed: $closed, required: &[$($req),*], fields: &[$(($k, $v)),*] }
    };
}

const DEVICE: Object = obj!(false, [], [
    "host" => Shape::Text, "role" => Shape::Word(&["work", "files", "person"]),
    "kind" => Shape::Word(&["lina", "file"]), "deny" => Shape::List(&Shape::Filled, None),
    "volumes" => Shape::List(&Shape::Filled, None), "root" => Shape::Filled,
    "model_check" => Shape::Http, "scan_s" => Shape::Whole(Some(1)),
    "cap" => Shape::Whole(Some(1)), "named_cap" => Shape::Whole(Some(1)),
    "last" => Shape::Last, "fast" => Shape::Bool, "no_repo" => Shape::Bool,
    "off" => Shape::Bool, "auto" => Shape::Bool, "lina" => Shape::Text,
]);
const RUNNER: Object = obj!(false, [], [
    "type" => Shape::Text, "argv" => Shape::List(&Shape::Text, None),
    "follow_up_argv" => Shape::List(&Shape::Text, None), "model_args" => Shape::List(&Shape::Text, None),
    "on" => Shape::Bool, "model" => Shape::Text, "fallback_model" => Shape::Text,
    "access" => Shape::Word(ACCESS),
]);
const ALIAS: Object =
    obj!(false, [], ["provider" => Shape::Text, "id" => Shape::Text, "thinking" => Shape::Text]);
const WHEN: Object = obj!(false, [], [
    "runner_label" => Shape::Text, "labels_any" => Shape::List(&Shape::Text, None),
    "size" => Shape::List(&Shape::Word(&["S", "M", "L"]), None),
]);
const RULE: Object = obj!(false, ["name", "runner"], [
    "name" => Shape::Text, "when" => Shape::Fields(&WHEN), "runner" => Shape::Text,
]);
const MODELS: Object = obj!(true, [], [
    "aliases" => Shape::Names(&Shape::Fields(&ALIAS), None),
    "defaults" => Shape::Names(&Shape::Text, None),
    "fallback" => Shape::Text,
]);
const WORKER: Object = obj!(true, [], [
    "default_runner" => Shape::Text,
    "access" => Shape::Names(&Shape::Word(ACCESS), None),
    "runners" => Shape::Names(&Shape::Fields(&RUNNER), Some(64)),
    "models" => Shape::Fields(&MODELS),
    "routing" => Shape::List(&Shape::Fields(&RULE), Some(64)),
]);
const DEVICES: Object =
    obj!(true, [], ["nodes" => Shape::Names(&Shape::Fields(&DEVICE), Some(128))]);
const TODOS: Object = obj!(true, [], ["ceiling" => Shape::Whole(Some(1)), "times" => Shape::List(&Shape::Clock, Some(24))]);
const NOTIFICATIONS: Object = obj!(true, [], [
    "enabled" => Shape::Bool,
]);
const CHOICE: Object = obj!(true, ["model", "reasoning_effort"], [
    "model" => Shape::Filled,
    "reasoning_effort" => Shape::Word(crate::world::agent::EFFORTS),
]);
const SUBAGENT: Object = obj!(true, [], [
    "S" => Shape::Fields(&CHOICE), "M" => Shape::Fields(&CHOICE), "L" => Shape::Fields(&CHOICE),
]);
const MODEL_USES: Object = obj!(true, [], [
    "goal" => Shape::Fields(&CHOICE), "subagent" => Shape::Fields(&SUBAGENT),
    "judge" => Shape::Fields(&CHOICE), "appraisal" => Shape::Fields(&CHOICE),
]);
const CHANNEL_READER: Object = obj!(true, ["item"], [
    "item" => Shape::Filled,
    "field" => Shape::Filled,
]);
const CALENDAR_READER: Object = obj!(true, ["item", "account"], [
    "item" => Shape::Filled,
    "field" => Shape::Filled,
    "account" => Shape::CalendarId,
]);
const DISCORD_READER: Object = obj!(true, ["item", "account"], [
    "item" => Shape::Filled,
    "field" => Shape::Filled,
    "account" => Shape::Filled,
]);
const MAIL_READER: Object = obj!(true, ["item"], [
    "item" => Shape::Filled,
    "field" => Shape::Filled,
    // No effect since lina#1911; a stored document that holds it is checked whole at the next change.
    "shared_mailboxes" => Shape::List(&Shape::Filled, Some(128)),
]);
const CHANNEL_READERS: Object = obj!(true, [], [
    "calendar" => Shape::Fields(&CALENDAR_READER),
    "discord" => Shape::Fields(&DISCORD_READER),
    "mail" => Shape::Fields(&MAIL_READER),
    "slack" => Shape::Fields(&CHANNEL_READER),
]);
const INTAKE_OUTSIDE_RULE: Object = obj!(true, ["name", "version", "route"], [
    "name" => Shape::Filled,
    "version" => Shape::Filled,
    "channel" => Shape::Filled,
    "sender" => Shape::Filled,
    "contains" => Shape::Filled,
    "route" => Shape::Word(&["new_goal", "attach_goal", "owner_todo", "idea", "aside", "pass", "observe", "routine_proposal"]),
    "strength" => Shape::Word(&["explicit", "inferred"]),
    "kind" => Shape::Filled,
    "size" => Shape::Word(&["S", "M", "L"]),
    "enabled" => Shape::Bool,
]);
const INTAKE_KIT_RULE: Object = obj!(true, ["name", "work_kit"], [
    "name" => Shape::Filled,
    "kind" => Shape::Filled,
    "keyword" => Shape::Filled,
    "work_kit" => Shape::Filled,
    "size" => Shape::Word(&["S", "M", "L"]),
]);
const INTAKE_TODO_RULE: Object = obj!(true, ["domain", "agent", "keywords"], [
    "domain" => Shape::Filled,
    "agent" => Shape::Filled,
    "keywords" => Shape::List(&Shape::Filled, Some(64)),
]);
const INTAKE_ACCEPT_MODE: Object = obj!(true, [], [
    "owner" => Shape::Word(&["off", "observe", "auto"]),
    "agent" => Shape::Word(&["off", "observe", "auto"]),
    "outside" => Shape::Word(&["off", "observe", "auto"]),
]);
const INTAKE: Object = obj!(true, [], [
    "accept_mode" => Shape::Fields(&INTAKE_ACCEPT_MODE),
    "outside_rules" => Shape::List(&Shape::Fields(&INTAKE_OUTSIDE_RULE), Some(128)),
    "kit_rules" => Shape::List(&Shape::Fields(&INTAKE_KIT_RULE), Some(128)),
    "todo_domain_rules" => Shape::List(&Shape::Fields(&INTAKE_TODO_RULE), Some(64)),
    "daily_preparations" => Shape::Whole(Some(0)),
    "model_enabled" => Shape::Bool,
    "model" => Shape::Filled,
    "reasoning_effort" => Shape::Word(crate::world::agent::EFFORTS),
]);
const APPROVALS: Object = obj!(true, [], ["passkey" => Shape::Bool]);
const CACHE_BREAK_ALERT: Object = obj!(true, [], [
    "enabled" => Shape::Bool, "threshold_micro_usd" => Shape::Whole(Some(0)),
]);
const RESEARCH_SOURCES: Object = obj!(true, ["preferred"], [
    "preferred" => Shape::List(&Shape::Filled, None),
]);
const RESEARCH_KIT: Object = obj!(true, ["sources"], [
    "sources" => Shape::Fields(&RESEARCH_SOURCES),
]);
const OPERATIONS_SERVICE: Object = obj!(true, ["name", "machine", "check"], [
    "name" => Shape::Filled,
    "machine" => Shape::Filled,
    "check" => Shape::Filled,
]);
const OPERATIONS_THRESHOLDS: Object = obj!(true, ["recover_within_seconds"], [
    "recover_within_seconds" => Shape::Whole(Some(1)),
]);
const OPERATIONS_KIT: Object = obj!(true, ["machines", "services", "thresholds"], [
    "machines" => Shape::List(&Shape::Filled, None),
    "services" => Shape::List(&Shape::Fields(&OPERATIONS_SERVICE), None),
    "thresholds" => Shape::Fields(&OPERATIONS_THRESHOLDS),
]);
const KITS: Object = obj!(true, [], [
    "research" => Shape::Fields(&RESEARCH_KIT),
    "operations" => Shape::Fields(&OPERATIONS_KIT),
]);
const BACKUP: Object = obj!(true, [], [
    "target" => Shape::Folder,
    "schedule" => Shape::Word(crate::settings::BACKUP_SCHEDULES),
    "keep_days" => Shape::Whole(Some(1)),
]);
const AMOUNT: Shape = Shape::Between(0, Caps::MOST_AMOUNT);
const SPENDING: Object = obj!(true, ["day", "month", "margin_percent"], [
    "day" => AMOUNT, "month" => AMOUNT, "margin_percent" => Shape::Between(0, i32::MAX as i64),
]);
const SETTINGS: Object = obj!(true, [], [
    "backup" => Shape::Fields(&BACKUP),
    "model_uses" => Shape::Fields(&MODEL_USES),
    "approvals" => Shape::Fields(&APPROVALS),
    "cache_break_alert" => Shape::Fields(&CACHE_BREAK_ALERT),
    "channels" => Shape::Names(&Shape::Bool, None),
    "channel_readers" => Shape::Fields(&CHANNEL_READERS),
    "devices" => Shape::Fields(&DEVICES),
    "day_start_hour" => Shape::Whole(Some(0)),
    "day_start_hours" => Shape::Names(&Shape::Whole(Some(0)), Some(256)),
    "notifications" => Shape::Fields(&NOTIFICATIONS),
    "intake" => Shape::Fields(&INTAKE),
    "kits" => Shape::Fields(&KITS),
    "spending" => Shape::Fields(&SPENDING),
    "todos" => Shape::Fields(&TODOS), "worker" => Shape::Fields(&WORKER),
]);

pub(super) fn check(settings: &Value) -> Vec<(String, String)> {
    let mut faults = Vec::new();
    walk(&Shape::Fields(&SETTINGS), settings, "", &mut faults);
    runners_named(settings, &mut faults);
    times_named(settings, &mut faults);
    day_start_named(settings, &mut faults);
    kits_named(settings, &mut faults);
    faults
}

impl Shape {
    fn holds(&self, value: &Value) -> bool {
        match self {
            Shape::Bool => value.is_boolean(),
            Shape::Whole(least) => value.as_i64().is_some_and(|w| least.is_none_or(|l| w >= l)),
            Shape::Between(least, most) => value
                .as_i64()
                .is_some_and(|w| (*least..=*most).contains(&w)),
            Shape::Text => value.is_string(),
            Shape::Filled => value
                .as_str()
                .is_some_and(|t| t.chars().any(|c| !c.is_whitespace())),
            Shape::CalendarId => value.as_str().is_some_and(super::is_calendar_id),
            Shape::Http => value.as_str().is_some_and(http_url),
            Shape::Word(words) => value.as_str().is_some_and(|t| words.contains(&t)),
            Shape::Last => value.is_boolean() || value.is_i64() || value.is_u64(),
            Shape::Clock => value.as_str().is_some_and(clock),
            Shape::Folder => value
                .as_str()
                .is_some_and(|t| std::path::Path::new(t).is_absolute()),
            Shape::Any => true,
            Shape::List(..) | Shape::Names(..) | Shape::Fields(_) => false,
        }
    }

    fn wants(&self) -> String {
        match self {
            Shape::Bool => "must be true or false".to_owned(),
            Shape::Whole(Some(l)) => format!("must be a whole number of at least {l}"),
            Shape::Whole(None) => "must be a whole number".to_owned(),
            Shape::Between(least, most) => {
                format!("must be a whole number from {least} to {most}")
            }
            Shape::Text => "must be a text".to_owned(),
            Shape::Filled => "must be a text that is not blank".to_owned(),
            Shape::CalendarId => "must be an explicit calendar ID".to_owned(),
            Shape::Http => "must be an http:// or https:// URL with a host".to_owned(),
            Shape::Word(words) => format!("must be one of {}", words.join(", ")),
            Shape::Last => "must be true, false or a whole number".to_owned(),
            Shape::Clock => "must be a time HH:MM".to_owned(),
            Shape::Folder => "must be the absolute path of a folder".to_owned(),
            Shape::List(..) => "must be a list".to_owned(),
            Shape::Names(..) | Shape::Fields(_) => "must be an object".to_owned(),
            Shape::Any => String::new(),
        }
    }
}

fn walk(shape: &Shape, value: &Value, path: &str, faults: &mut Vec<(String, String)>) {
    match (shape, value) {
        (Shape::List(item, most), Value::Array(items)) => {
            if let Some(most) = most.filter(|m| items.len() > *m) {
                faults.push((path.to_owned(), format!("at most {most} entries")));
            }
            for (i, v) in items.iter().enumerate() {
                walk(item, v, &format!("{path}[{i}]"), faults);
            }
        }
        (Shape::Any, Value::Array(items)) => {
            for (i, v) in items.iter().enumerate() {
                walk(&Shape::Any, v, &format!("{path}[{i}]"), faults);
            }
        }
        (Shape::Names(item, most), Value::Object(entries)) => {
            if let Some(most) = most.filter(|m| entries.len() > *m) {
                faults.push((path.to_owned(), format!("at most {most} entries")));
            }
            for (name, v) in entries {
                walk(item, v, &child(path, name), faults);
            }
        }
        (Shape::Any, Value::Object(entries)) => {
            for (key, v) in entries {
                let at = child(path, key);
                match kept_out(key) {
                    Some(msg) => faults.push((at, msg.to_owned())),
                    None => walk(&Shape::Any, v, &at, faults),
                }
            }
        }
        (Shape::Fields(object), Value::Object(entries)) => {
            for name in object.required {
                if !entries.contains_key(*name) {
                    faults.push((child(path, name), "required".to_owned()));
                }
            }
            for (key, v) in entries {
                let at = child(path, key);
                match object.fields.iter().find(|(name, _)| name == key) {
                    Some((_, sub)) => walk(sub, v, &at, faults),
                    None => {
                        if let Some(msg) = kept_out(key) {
                            faults.push((at, msg.to_owned()));
                            continue;
                        }
                        if object.closed {
                            let known: Vec<&str> = object.fields.iter().map(|(n, _)| *n).collect();
                            faults.push((at, format!("unknown key (known: {})", known.join(", "))));
                        } else {
                            walk(&Shape::Any, v, &at, faults);
                        }
                    }
                }
            }
        }
        _ if shape.holds(value) => {}
        _ => faults.push((path.to_owned(), shape.wants())),
    }
}

fn kept_out(key: &str) -> Option<&'static str> {
    let lower = key.to_lowercase();
    if lower == "env" {
        Some("a runner's env is never kept in the work settings")
    } else if SECRETS.iter().any(|s| lower.contains(s)) {
        Some("credential-like keys are never kept in the work settings")
    } else {
        None
    }
}

fn runners_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    let runners = settings
        .pointer("/worker/runners")
        .and_then(Value::as_object);
    let known = |name: &str| {
        name == BUILT_IN_RUNNER
            || name == PRIOR_RUNNER
            || runners.is_some_and(|r| r.contains_key(name))
    };
    let default = settings
        .pointer("/worker/default_runner")
        .map(|n| ("worker.default_runner".to_owned(), n));
    let rules = settings
        .pointer("/worker/routing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, rule)| Some((format!("worker.routing[{i}].runner"), rule.get("runner")?)));
    for (path, name) in default.into_iter().chain(rules) {
        // An external agent is never a default or a fallback (lina-legacy#973): only a goal names it, on a task.
        if let Some(name) = name
            .as_str()
            .filter(|n| crate::goals::node_tools::is_agent(n))
        {
            faults.push((
                path,
                format!("{name} is an external agent: a goal names it on a task, never here"),
            ));
            continue;
        }
        if let Some(name) = name.as_str().filter(|n| !known(n)) {
            faults.push((
                path,
                format!("no runner {name:?}: name one of worker.runners or {BUILT_IN_RUNNER}"),
            ));
        }
    }
}

/// Empty `todos.times` would prevent held to-dos from ever being shown.
fn times_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    if settings
        .pointer("/todos/times")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        faults.push(("todos.times".to_owned(), "at least one time".to_owned()));
    }
}

fn day_start_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    let check_hour = |path: String, value: &Value, faults: &mut Vec<(String, String)>| {
        if let Some(h) = value.as_i64()
            && !(0..=23).contains(&h)
        {
            faults.push((path, "must be a whole number from 0 to 23".to_owned()));
        }
    };
    if let Some(v) = settings.get("day_start_hour") {
        check_hour("day_start_hour".to_owned(), v, faults);
    }
    if let Some(map) = settings.get("day_start_hours").and_then(Value::as_object) {
        for (person, v) in map {
            if !person.chars().any(|c| !c.is_whitespace()) {
                faults.push((
                    child("day_start_hours", person),
                    "person id must not be blank".to_owned(),
                ));
            }
            check_hour(child("day_start_hours", person), v, faults);
        }
    }
}

fn kits_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    let has_fault = |faults: &[(String, String)], path: &str| {
        faults.iter().any(|(p, _)| {
            p == path
                || p.strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
        })
    };
    if settings.pointer("/kits/research").is_some()
        && !has_fault(faults, "kits.research")
        && let Err(err) = crate::goals::kit::research::Config::from_settings(settings)
    {
        faults.push(("kits.research".to_owned(), err.to_string()));
    }
    if settings.pointer("/kits/operations").is_some()
        && !has_fault(faults, "kits.operations")
        && let Err(err) = crate::goals::kit::operations::Config::from_settings(settings)
    {
        faults.push(("kits.operations".to_owned(), err.to_string()));
    }
}

fn clock(text: &str) -> bool {
    matches!(
        text.as_bytes(),
        [b'0' | b'1', b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9']
            | [b'2', b'0'..=b'3', b':', b'0'..=b'5', b'0'..=b'9']
    )
}

fn child(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn http_url(text: &str) -> bool {
    let Some(rest) = text
        .strip_prefix("http://")
        .or_else(|| text.strip_prefix("https://"))
    else {
        return false;
    };
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    host > 0
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c))
}
