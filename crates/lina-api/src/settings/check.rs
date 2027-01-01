// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the settings may hold: `Settings` of `contracts/openapi/platform.yaml`, with the rules between
//! entries that a schema cannot say.

use crate::json::Json;

/// Where the document breaks a rule, and which.
pub(crate) type Fault = (String, String);

const MOST_AMOUNT: i64 = (1 << 53) - 1;
const ACCESS: &[&str] = &["read-only", "workspace-write", "full"];
const SIZES: &[&str] = &["S", "M", "L"];
const MODES: &[&str] = &["off", "observe", "auto"];
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const ROUTES: &[&str] = &[
    "new_goal",
    "attach_goal",
    "owner_todo",
    "idea",
    "aside",
    "pass",
    "observe",
    "routine_proposal",
];
const SECRETS: &[&str] = &["key", "token", "secret", "password"];
/// Runners that work without an entry of their own.
const BUILT_IN: &[&str] = &["lina-engine", "claude"];

enum Shape {
    Bool,
    Whole(i64, i64),
    Text,
    Filled,
    /// The name of a machine, a service or a check.
    Name,
    Calendar,
    Http,
    Word(&'static [&'static str]),
    BoolOrWhole,
    Clock,
    /// Named from the root, so it means the same to every program that reads it.
    Folder,
    /// At least and at most so many.
    List(&'static Shape, usize, usize),
    /// An object whose keys are names that the owner gives.
    Names(&'static Shape, usize),
    Fields(&'static Object),
}

struct Object {
    /// Takes no other field. An open one keeps any, except what looks like a secret.
    closed: bool,
    required: &'static [&'static str],
    fields: &'static [(&'static str, Shape)],
}

use Shape::*;

const ANY: usize = usize::MAX;
const TEXTS: Shape = List(&Text, 0, ANY);
const FILLED: Shape = List(&Filled, 0, ANY);
const FROM_0: Shape = Whole(0, i64::MAX);
const FROM_1: Shape = Whole(1, i64::MAX);
const HOUR: Shape = Whole(0, 23);
const AMOUNT: Shape = Whole(0, MOST_AMOUNT);

const fn closed(
    required: &'static [&'static str],
    fields: &'static [(&'static str, Shape)],
) -> Object {
    Object {
        closed: true,
        required,
        fields,
    }
}

const fn open(
    required: &'static [&'static str],
    fields: &'static [(&'static str, Shape)],
) -> Object {
    Object {
        closed: false,
        required,
        fields,
    }
}

const SETTINGS: Object = closed(
    &[],
    &[
        ("backup", Fields(&BACKUP)),
        ("cache_break_alert", Fields(&CACHE_BREAK_ALERT)),
        ("channel_readers", Fields(&READERS)),
        ("channels", Names(&Bool, ANY)),
        ("day_start_hour", HOUR),
        ("day_start_hours", Names(&HOUR, 256)),
        ("devices", Fields(&DEVICES)),
        ("intake", Fields(&INTAKE)),
        ("kits", Fields(&KITS)),
        ("notifications", Fields(&closed(&[], &[("enabled", Bool)]))),
        ("spending", Fields(&SPENDING)),
        ("todos", Fields(&TODOS)),
        ("worker", Fields(&WORKER)),
    ],
);
const BACKUP: Object = closed(
    &[],
    &[
        ("target", Folder),
        ("schedule", Word(&["daily", "weekly"])),
        ("keep_days", FROM_1),
    ],
);
const CACHE_BREAK_ALERT: Object =
    closed(&[], &[("enabled", Bool), ("threshold_micro_usd", FROM_0)]);
const SPENDING: Object = closed(
    &["day", "month", "margin_percent"],
    &[
        ("day", AMOUNT),
        ("month", AMOUNT),
        ("margin_percent", Whole(0, i32::MAX as i64)),
    ],
);
const TODOS: Object = closed(&[], &[("ceiling", FROM_1), ("times", List(&Clock, 1, 24))]);

const READERS: Object = closed(
    &[],
    &[
        ("calendar", Fields(&CALENDAR)),
        ("discord", Fields(&DISCORD)),
        ("mail", Fields(&MAIL)),
        ("slack", Fields(&SLACK)),
    ],
);
const CALENDAR: Object = closed(
    &["item", "account"],
    &[("item", Filled), ("field", Filled), ("account", Calendar)],
);
const DISCORD: Object = closed(
    &["item", "account"],
    &[("item", Filled), ("field", Filled), ("account", Filled)],
);
const MAIL: Object = closed(
    &["item"],
    &[
        ("item", Filled),
        ("field", Filled),
        ("shared_mailboxes", List(&Filled, 0, 128)),
    ],
);
const SLACK: Object = closed(&["item"], &[("item", Filled), ("field", Filled)]);

const DEVICES: Object = closed(&[], &[("nodes", Names(&Fields(&DEVICE), 128))]);
const DEVICE: Object = open(
    &[],
    &[
        ("host", Text),
        ("role", Word(&["work", "files", "person"])),
        ("kind", Word(&["lina", "file"])),
        ("deny", FILLED),
        ("volumes", FILLED),
        ("root", Filled),
        ("model_check", Http),
        ("scan_s", FROM_1),
        ("cap", FROM_1),
        ("named_cap", FROM_1),
        ("last", BoolOrWhole),
        ("fast", Bool),
        ("no_repo", Bool),
        ("off", Bool),
        ("auto", Bool),
        ("lina", Text),
    ],
);

const WORKER: Object = closed(
    &[],
    &[
        ("default_runner", Text),
        ("access", Names(&Word(ACCESS), ANY)),
        ("runners", Names(&Fields(&RUNNER), 64)),
        ("models", Fields(&MODELS)),
        ("routing", List(&Fields(&RULE), 0, 64)),
    ],
);
const RUNNER: Object = open(
    &[],
    &[
        ("type", Text),
        ("argv", TEXTS),
        ("follow_up_argv", TEXTS),
        ("model_args", TEXTS),
        ("on", Bool),
        ("model", Text),
        ("fallback_model", Text),
        ("access", Word(ACCESS)),
    ],
);
const MODELS: Object = closed(
    &[],
    &[
        ("aliases", Names(&Fields(&ALIAS), ANY)),
        ("defaults", Names(&Text, ANY)),
        ("fallback", Text),
    ],
);
const ALIAS: Object = open(&[], &[("provider", Text), ("id", Text), ("thinking", Text)]);
const RULE: Object = open(
    &["name", "runner"],
    &[("name", Text), ("when", Fields(&WHEN)), ("runner", Text)],
);
const WHEN: Object = open(
    &[],
    &[
        ("runner_label", Text),
        ("labels_any", TEXTS),
        ("size", List(&Word(SIZES), 0, ANY)),
    ],
);

const INTAKE: Object = closed(
    &[],
    &[
        ("accept_mode", Fields(&ACCEPT_MODE)),
        ("outside_rules", List(&Fields(&OUTSIDE_RULE), 0, 128)),
        ("kit_rules", List(&Fields(&KIT_RULE), 0, 128)),
        ("todo_domain_rules", List(&Fields(&TODO_RULE), 0, 64)),
        ("daily_preparations", FROM_0),
        ("model_enabled", Bool),
        ("model", Filled),
        ("reasoning_effort", Word(EFFORTS)),
    ],
);
const ACCEPT_MODE: Object = closed(
    &[],
    &[
        ("owner", Word(MODES)),
        ("agent", Word(MODES)),
        ("outside", Word(MODES)),
    ],
);
const OUTSIDE_RULE: Object = closed(
    &["name", "version", "route"],
    &[
        ("name", Filled),
        ("version", Filled),
        ("channel", Filled),
        ("sender", Filled),
        ("contains", Filled),
        ("route", Word(ROUTES)),
        ("strength", Word(&["explicit", "inferred"])),
        ("kind", Filled),
        ("size", Word(SIZES)),
        ("enabled", Bool),
    ],
);
const KIT_RULE: Object = closed(
    &["name", "work_kit"],
    &[
        ("name", Filled),
        ("kind", Filled),
        ("keyword", Filled),
        ("work_kit", Filled),
        ("size", Word(SIZES)),
    ],
);
const TODO_RULE: Object = closed(
    &["domain", "agent", "keywords"],
    &[
        ("domain", Filled),
        ("agent", Filled),
        ("keywords", List(&Filled, 0, 64)),
    ],
);

const KITS: Object = closed(
    &[],
    &[
        ("research", Fields(&RESEARCH)),
        ("operations", Fields(&OPERATIONS)),
    ],
);
const RESEARCH: Object = closed(&["sources"], &[("sources", Fields(&SOURCES))]);
const SOURCES: Object = closed(&["preferred"], &[("preferred", FILLED)]);
const OPERATIONS: Object = closed(
    &["machines", "services", "thresholds"],
    &[
        ("machines", List(&Name, 0, ANY)),
        ("services", List(&Fields(&SERVICE), 0, ANY)),
        ("thresholds", Fields(&THRESHOLDS)),
    ],
);
const SERVICE: Object = closed(
    &["name", "machine", "check"],
    &[("name", Name), ("machine", Name), ("check", Name)],
);
const THRESHOLDS: Object = closed(
    &["recover_within_seconds"],
    &[("recover_within_seconds", Whole(1, u32::MAX as i64))],
);

/// Every rule that the document breaks. Without one it can be saved.
pub(crate) fn check(document: &Json) -> Vec<Fault> {
    let mut faults = vec![];
    for (name, why) in [
        ("model_uses", "LINA chooses the models itself"),
        ("approvals", "this core has no passkey check yet"),
    ] {
        if document.get(name).is_some() {
            faults.push((name.to_owned(), why.to_owned()));
        }
    }
    if faults.is_empty() {
        walk(&Fields(&SETTINGS), document, "", &mut faults);
        runners(document, &mut faults);
    }
    faults
}

fn child(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

fn walk(shape: &Shape, value: &Json, path: &str, faults: &mut Vec<Fault>) {
    let mut fault = |path: String, why: String| faults.push((path, why));
    match (shape, value) {
        (List(item, least, most), Json::List(items)) => {
            if items.len() < *least {
                fault(path.to_owned(), format!("at least {least} entries"));
            }
            if items.len() > *most {
                fault(path.to_owned(), format!("at most {most} entries"));
            }
            for (i, value) in items.iter().enumerate() {
                walk(item, value, &format!("{path}[{i}]"), faults);
            }
        }
        (Names(item, most), Json::Object(entries)) => {
            if entries.len() > *most {
                fault(path.to_owned(), format!("at most {most} entries"));
            }
            for (name, value) in entries {
                let at = child(path, name);
                if name.trim().is_empty() {
                    faults.push((at, "a name must not be blank".to_owned()));
                } else {
                    walk(item, value, &at, faults);
                }
            }
        }
        (Fields(object), Json::Object(entries)) => {
            for name in object.required {
                if value.get(name).is_none() {
                    fault(child(path, name), "required".to_owned());
                }
            }
            for (name, value) in entries {
                let at = child(path, name);
                let known = object.fields.iter().find(|(known, _)| known == name);
                if let Some((_, shape)) = known {
                    walk(shape, value, &at, faults);
                } else if object.closed {
                    let known: Vec<_> = object.fields.iter().map(|(name, _)| *name).collect();
                    let why = format!("unknown key (known: {})", known.join(", "));
                    faults.push((at, why));
                } else {
                    secrets(name, value, at, faults);
                }
            }
        }
        _ if shape.holds(value) => {}
        _ => fault(path.to_owned(), shape.wants()),
    }
}

/// A field that the contract leaves open. The settings are shown and kept in every version, so a
/// secret does not belong in them.
fn secrets(name: &str, value: &Json, path: String, faults: &mut Vec<Fault>) {
    let lower = name.to_lowercase();
    if lower == "env" || SECRETS.iter().any(|word| lower.contains(word)) {
        let why = "the settings keep no keys, passwords or environments";
        faults.push((path, why.to_owned()));
        return;
    }
    nested_secrets(value, &path, faults);
}

fn nested_secrets(value: &Json, path: &str, faults: &mut Vec<Fault>) {
    match value {
        Json::Object(entries) => {
            for (name, value) in entries {
                secrets(name, value, child(path, name), faults);
            }
        }
        Json::List(items) => {
            for (i, value) in items.iter().enumerate() {
                nested_secrets(value, &format!("{path}[{i}]"), faults);
            }
        }
        _ => {}
    }
}

/// Work goes only to a runner that exists.
fn runners(document: &Json, faults: &mut Vec<Fault>) {
    let Some(worker) = document.get("worker") else {
        return;
    };
    let named = worker.get("runners");
    let known = |name: &str| {
        BUILT_IN.contains(&name) || named.is_some_and(|runners| runners.get(name).is_some())
    };
    let rules = worker.get("routing").map(Json::list).unwrap_or_default();
    let rules = rules.iter().enumerate().map(|(i, rule)| {
        let path = format!("worker.routing[{i}].runner");
        (path, rule.text_at(&["runner"]))
    });
    let default = worker.text_at(&["default_runner"]);
    for (path, name) in rules.chain([("worker.default_runner".to_owned(), default)]) {
        if let Some(name) = name.filter(|name| !known(name)) {
            faults.push((path, format!("there is no runner {name:?}")));
        }
    }
}

impl Shape {
    fn holds(&self, value: &Json) -> bool {
        let text = |fits: fn(&str) -> bool| value.text().is_some_and(fits);
        match self {
            Bool => matches!(value, Json::Bool(_)),
            Whole(least, most) => {
                matches!(value, Json::Int(number) if (least..=most).contains(&number))
            }
            Text => value.text().is_some(),
            Filled => text(|text| !text.trim().is_empty()),
            Name => text(name),
            Calendar => text(calendar),
            Http => text(http_url),
            Word(words) => value.text().is_some_and(|text| words.contains(&text)),
            BoolOrWhole => matches!(value, Json::Bool(_) | Json::Int(_)),
            Clock => text(clock),
            Folder => text(|text| std::path::Path::new(text).is_absolute()),
            List(..) | Names(..) | Fields(_) => false,
        }
    }

    fn wants(&self) -> String {
        match self {
            Bool => "must be true or false",
            Whole(least, i64::MAX) => {
                return format!("must be a whole number of at least {least}");
            }
            Whole(least, most) => {
                return format!("must be a whole number from {least} to {most}");
            }
            Text => "must be a text",
            Filled => "must be a text that is not blank",
            Name => "must be 1 to 64 letters, digits, dots, dashes or underscores",
            Calendar => "must be an explicit calendar ID",
            Http => "must be an http:// or https:// URL with a host",
            Word(words) => return format!("must be one of {}", words.join(", ")),
            BoolOrWhole => "must be true, false or a whole number",
            Clock => "must be a time HH:MM",
            Folder => "must be the absolute path of a folder",
            List(..) => "must be a list",
            Names(..) | Fields(_) => "must be an object",
        }
        .to_owned()
    }
}

fn name(text: &str) -> bool {
    let first = text
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    let rest = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    first && text.len() <= 64 && text.bytes().all(rest)
}

/// `primary` can mean another calendar after a new sign-in.
fn calendar(text: &str) -> bool {
    let apart = |c: char| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\');
    !text.is_empty()
        && !text.eq_ignore_ascii_case("primary")
        && !matches!(text, "." | ".." | "events")
        && !text.contains(apart)
}

fn http_url(text: &str) -> bool {
    let rest = text.strip_prefix("http://");
    let rest = rest.or_else(|| text.strip_prefix("https://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
        && !text.contains(|c: char| c.is_whitespace() || c.is_control())
}

fn clock(text: &str) -> bool {
    let Some((hour, minute)) = text.split_once(':') else {
        return false;
    };
    let below = |text: &str, end: u8| {
        text.len() == 2
            && text.bytes().all(|byte| byte.is_ascii_digit())
            && text.parse().is_ok_and(|number: u8| number < end)
    };
    below(hour, 24) && below(minute, 60)
}
