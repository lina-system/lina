//! Whether settings may be stored: the `Settings` schema of docs/api/settings-client.yaml, so every revision the core
//! writes stays valid against the schema its reads are tested with, and a few rules beside it. One table per object of
//! the schema and one interpreter over them.

use serde_json::Value;

/// The runner `lina worker` has without configuring it.
const BUILT_IN_RUNNER: &str = "claude";

const ACCESS: &[&str] = &["read-only", "workspace-write", "full"];

/// The credential-like key names, in lower case. Like a runner's `env`, they are never kept in the settings.
const SECRETS: &[&str] = &["key", "token", "secret", "password"];

/// What a value must be.
enum Shape {
    Bool,
    /// An integer, at least this when there is a bound.
    Whole(Option<i64>),
    Text,
    /// A text with a character that is not white space.
    Filled,
    /// An `http://` or `https://` URL with a host.
    Http,
    /// One of these texts.
    Word(&'static [&'static str]),
    /// True, false or an integer.
    Last,
    /// A time of day, `HH:MM`.
    Clock,
    /// A list of this shape, of at most this many items when there is a bound.
    List(&'static Shape, Option<usize>),
    /// An object whose keys are names someone chose (a device, a runner, an alias, a mode, an agent), each value of
    /// this shape, at most this many when there is a bound. A name is a setting, not a field, so a runner named
    /// `monkey` is not credential-like.
    Names(&'static Shape, Option<usize>),
    Fields(&'static Object),
}

/// An object whose keys are fields.
struct Object {
    /// Whether a key the table does not name is refused (`additionalProperties: false`).
    closed: bool,
    required: &'static [&'static str],
    fields: &'static [(&'static str, Shape)],
}

const DEVICE: Object = Object {
    closed: false,
    required: &[],
    fields: &[
        ("host", Shape::Text),
        ("role", Shape::Word(&["work", "files", "person"])),
        ("kind", Shape::Word(&["lina", "file"])),
        ("deny", Shape::List(&Shape::Filled, None)),
        ("volumes", Shape::List(&Shape::Filled, None)),
        ("root", Shape::Filled),
        ("model_check", Shape::Http),
        ("scan_s", Shape::Whole(Some(1))),
        ("cap", Shape::Whole(Some(1))),
        ("named_cap", Shape::Whole(Some(1))),
        ("last", Shape::Last),
        ("fast", Shape::Bool),
        ("no_repo", Shape::Bool),
        ("off", Shape::Bool),
        ("auto", Shape::Bool),
        ("lina", Shape::Text),
    ],
};

const RUNNER: Object = Object {
    closed: false,
    required: &[],
    fields: &[
        ("type", Shape::Text),
        ("argv", Shape::List(&Shape::Text, None)),
        ("follow_up_argv", Shape::List(&Shape::Text, None)),
        ("model_args", Shape::List(&Shape::Text, None)),
        ("on", Shape::Bool),
        ("model", Shape::Text),
        ("fallback_model", Shape::Text),
        ("access", Shape::Word(ACCESS)),
    ],
};

const ALIAS: Object = Object {
    closed: false,
    required: &[],
    fields: &[
        ("provider", Shape::Text),
        ("id", Shape::Text),
        ("thinking", Shape::Text),
    ],
};

const WHEN: Object = Object {
    closed: false,
    required: &[],
    fields: &[
        ("runner_label", Shape::Text),
        ("labels_any", Shape::List(&Shape::Text, None)),
        ("size", Shape::List(&Shape::Word(&["S", "M", "L"]), None)),
    ],
};

const RULE: Object = Object {
    closed: false,
    required: &["name", "runner"],
    fields: &[
        ("name", Shape::Text),
        ("when", Shape::Fields(&WHEN)),
        ("runner", Shape::Text),
    ],
};

const MODELS: Object = Object {
    closed: true,
    required: &[],
    fields: &[
        ("aliases", Shape::Names(&Shape::Fields(&ALIAS), None)),
        ("defaults", Shape::Names(&Shape::Text, None)),
        ("fallback", Shape::Text),
    ],
};

const WORKER: Object = Object {
    closed: true,
    required: &[],
    fields: &[
        ("default_runner", Shape::Text),
        ("access", Shape::Names(&Shape::Word(ACCESS), None)),
        ("runners", Shape::Names(&Shape::Fields(&RUNNER), Some(64))),
        ("models", Shape::Fields(&MODELS)),
        ("routing", Shape::List(&Shape::Fields(&RULE), Some(64))),
    ],
};

const DEVICES: Object = Object {
    closed: true,
    required: &[],
    fields: &[("workers", Shape::Names(&Shape::Fields(&DEVICE), Some(128)))],
};

const TODOS: Object = Object {
    closed: true,
    required: &[],
    fields: &[
        ("ceiling", Shape::Whole(Some(1))),
        ("times", Shape::List(&Shape::Clock, Some(24))),
    ],
};

const SETTINGS: Object = Object {
    closed: true,
    required: &[],
    fields: &[
        ("channels", Shape::Names(&Shape::Bool, None)),
        ("devices", Shape::Fields(&DEVICES)),
        ("todos", Shape::Fields(&TODOS)),
        ("worker", Shape::Fields(&WORKER)),
    ],
};

/// Each reason `settings` may not be stored, as (dotted path, message); empty when they may.
pub(super) fn check(settings: &Value) -> Vec<(String, String)> {
    let mut faults = Vec::new();
    walk(&Shape::Fields(&SETTINGS), settings, "", &mut faults);
    runners_named(settings, &mut faults);
    times_named(settings, &mut faults);
    faults
}

impl Shape {
    /// Whether a value that is not a list or an object has this shape.
    fn holds(&self, value: &Value) -> bool {
        match self {
            Shape::Bool => value.is_boolean(),
            Shape::Whole(least) => value
                .as_i64()
                .is_some_and(|whole| least.is_none_or(|least| whole >= least)),
            Shape::Text => value.is_string(),
            Shape::Filled => value
                .as_str()
                .is_some_and(|text| text.chars().any(|char| !char.is_whitespace())),
            Shape::Http => value.as_str().is_some_and(http_url),
            Shape::Word(words) => value.as_str().is_some_and(|text| words.contains(&text)),
            Shape::Last => value.is_boolean() || value.is_i64() || value.is_u64(),
            Shape::Clock => value.as_str().is_some_and(clock),
            Shape::List(..) | Shape::Names(..) | Shape::Fields(_) => false,
        }
    }

    fn wants(&self) -> String {
        match self {
            Shape::Bool => "must be true or false".to_owned(),
            Shape::Whole(Some(least)) => format!("must be a whole number of at least {least}"),
            Shape::Whole(None) => "must be a whole number".to_owned(),
            Shape::Text => "must be a text".to_owned(),
            Shape::Filled => "must be a text that is not blank".to_owned(),
            Shape::Http => "must be an http:// or https:// URL with a host".to_owned(),
            Shape::Word(words) => format!("must be one of {}", words.join(", ")),
            Shape::Last => "must be true, false or a whole number".to_owned(),
            Shape::Clock => "must be a time HH:MM".to_owned(),
            Shape::List(..) => "must be a list".to_owned(),
            Shape::Names(..) | Shape::Fields(_) => "must be an object".to_owned(),
        }
    }
}

fn walk(shape: &Shape, value: &Value, path: &str, faults: &mut Vec<(String, String)>) {
    match (shape, value) {
        (Shape::List(item, most), Value::Array(items)) => {
            if let Some(most) = most.filter(|most| items.len() > *most) {
                faults.push((path.to_owned(), format!("at most {most} entries")));
            }
            for (index, value) in items.iter().enumerate() {
                walk(item, value, &format!("{path}[{index}]"), faults);
            }
        }
        (Shape::Names(item, most), Value::Object(entries)) => {
            if let Some(most) = most.filter(|most| entries.len() > *most) {
                faults.push((path.to_owned(), format!("at most {most} entries")));
            }
            for (name, value) in entries {
                walk(item, value, &child(path, name), faults);
            }
        }
        (Shape::Fields(object), Value::Object(entries)) => {
            for name in object.required {
                if !entries.contains_key(*name) {
                    faults.push((child(path, name), "required".to_owned()));
                }
            }
            for (key, value) in entries {
                let at = child(path, key);
                if let Some(message) = kept_out(key) {
                    faults.push((at, message.to_owned()));
                    continue;
                }
                match object.fields.iter().find(|(name, _)| name == key) {
                    Some((_, shape)) => walk(shape, value, &at, faults),
                    None if object.closed => {
                        let known: Vec<&str> =
                            object.fields.iter().map(|(name, _)| *name).collect();
                        faults.push((at, format!("unknown key (known: {})", known.join(", "))));
                    }
                    None => free(value, &at, faults),
                }
            }
        }
        _ if shape.holds(value) => {}
        _ => faults.push((path.to_owned(), shape.wants())),
    }
}

/// A value of a field the schema leaves open: any shape, but no key in it is kept out.
fn free(value: &Value, path: &str, faults: &mut Vec<(String, String)>) {
    match value {
        Value::Object(entries) => {
            for (key, value) in entries {
                let at = child(path, key);
                match kept_out(key) {
                    Some(message) => faults.push((at, message.to_owned())),
                    None => free(value, &at, faults),
                }
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                free(value, &format!("{path}[{index}]"), faults);
            }
        }
        _ => {}
    }
}

/// Why a field named `key` is never kept in the settings, if it is not.
fn kept_out(key: &str) -> Option<&'static str> {
    let lower = key.to_lowercase();
    if lower == "env" {
        Some("a runner's env is never kept in the work settings")
    } else if SECRETS.iter().any(|secret| lower.contains(secret)) {
        Some("credential-like keys are never kept in the work settings")
    } else {
        None
    }
}

/// `worker.default_runner` and each rule's `runner` name a runner of `worker.runners` or the built-in one.
fn runners_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    let runners = settings
        .pointer("/worker/runners")
        .and_then(Value::as_object);
    let known = |name: &str| {
        name == BUILT_IN_RUNNER || runners.is_some_and(|runners| runners.contains_key(name))
    };
    let default = settings
        .pointer("/worker/default_runner")
        .map(|name| ("worker.default_runner".to_owned(), name));
    let rules = settings
        .pointer("/worker/routing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, rule)| {
            let runner = rule.get("runner")?;
            Some((format!("worker.routing[{index}].runner"), runner))
        });
    for (path, name) in default.into_iter().chain(rules) {
        if let Some(name) = name.as_str().filter(|name| !known(name)) {
            faults.push((
                path,
                format!("no runner {name:?}: name one of worker.runners or {BUILT_IN_RUNNER}"),
            ));
        }
    }
}

/// `todos.times`, when given, names a time: with none a held to-do would never be shown.
fn times_named(settings: &Value, faults: &mut Vec<(String, String)>) {
    let times = settings.pointer("/todos/times").and_then(Value::as_array);
    if times.is_some_and(Vec::is_empty) {
        faults.push(("todos.times".to_owned(), "at least one time".to_owned()));
    }
}

/// `^([01][0-9]|2[0-3]):[0-5][0-9]$`, the schema's pattern.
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

/// `^https?://[^/\s?#]+(?:[/?#]|$)`, the schema's pattern, of characters a URI may hold.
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
            .all(|char| char.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(char))
}
