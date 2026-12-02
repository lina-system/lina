//! The hub's own health checks. A check outside the core writes one small JSON file into `<home>/status/`, and the core
//! only reads them. An entry that cannot be served as a check is one error row with its reason, so the read neither
//! fails nor blocks on it; a directory or a FIFO named `x.json` is never opened.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};

const MAX_BYTES: u64 = 64 * 1024;

/// One row of the contract's `StatusCheck` shape.
#[derive(Serialize)]
pub(super) struct Row {
    name: String,
    ok: bool,
    line: String,
    at: f64,
    #[serde(rename = "staleAfter")]
    stale_after: Option<f64>,
    stale: bool,
    state: &'static str,
    file: String,
}

struct Check {
    name: String,
    ok: bool,
    line: String,
    at: f64,
    stale_after: f64,
}

/// A row for every `*.json` entry of the folder, newest `at` first; a missing folder has none.
pub(super) fn checks(folder: &Path, now: f64) -> Vec<Row> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .filter(|(name, _)| name.ends_with(".json") && !name.starts_with('.'))
        .collect();
    files.sort();
    let mut rows: Vec<Row> = files
        .iter()
        .map(|(name, path)| row(path, name, now))
        .collect();
    rows.sort_by(|a, b| b.at.total_cmp(&a.at));
    rows
}

fn row(path: &Path, file: &str, now: f64) -> Row {
    let metadata = fs::metadata(path);
    let read = match &metadata {
        Ok(metadata) if metadata.is_file() => read(path),
        Ok(_) => Err("not a regular file".to_owned()),
        Err(_) => Err("unreadable".to_owned()),
    };
    match read {
        Ok(check) => {
            let stale = now - check.at > check.stale_after;
            Row {
                name: check.name,
                ok: check.ok,
                line: check.line,
                at: check.at,
                stale_after: Some(check.stale_after),
                stale,
                state: if stale {
                    "stale"
                } else if check.ok {
                    "ok"
                } else {
                    "failing"
                },
                file: file.to_owned(),
            }
        }
        Err(reason) => {
            let modified = metadata
                .and_then(|metadata| metadata.modified())
                .map_or(now, seconds);
            Row {
                name: file.strip_suffix(".json").unwrap_or(file).to_owned(),
                ok: false,
                line: format!("{file}: {reason}"),
                at: modified,
                stale_after: None,
                stale: false,
                state: "error",
                file: file.to_owned(),
            }
        }
    }
}

fn seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// The check a regular file holds, or the short reason it is none.
fn read(path: &Path) -> Result<Check, String> {
    let mut raw = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut raw))
        .map_err(|_| "unreadable")?;
    if raw.len() as u64 > MAX_BYTES {
        return Err("too large".to_owned());
    }
    let text = str::from_utf8(&raw).map_err(|_| "not UTF-8")?;
    let Value::Object(data) = serde_json::from_str(text).map_err(|_| "not JSON")? else {
        return Err("not a JSON object".to_owned());
    };
    let stale_after = seconds_field(&data, "stale_after")?;
    if stale_after < 0.0 {
        return Err("stale_after is negative".to_owned());
    }
    Ok(Check {
        name: string(&data, "name")?,
        ok: boolean(&data, "ok")?,
        line: string(&data, "line")?,
        at: seconds_field(&data, "at")?,
        stale_after,
    })
}

fn field<'a>(data: &'a Map<String, Value>, key: &str) -> Result<&'a Value, String> {
    data.get(key).ok_or_else(|| format!("missing {key}"))
}

fn string(data: &Map<String, Value>, key: &str) -> Result<String, String> {
    match field(data, key)? {
        Value::String(text) => Ok(text.clone()),
        _ => Err(format!("{key} is not a string")),
    }
}

fn boolean(data: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match field(data, key)? {
        Value::Bool(flag) => Ok(*flag),
        _ => Err(format!("{key} is not a boolean")),
    }
}

/// A finite number: `1e999` parses as JSON, yet is no time the app could show.
fn seconds_field(data: &Map<String, Value>, key: &str) -> Result<f64, String> {
    match field(data, key)? {
        Value::Number(number) => number
            .as_f64()
            .filter(|seconds| seconds.is_finite())
            .ok_or_else(|| format!("{key} is not a finite number")),
        _ => Err(format!("{key} is not a number")),
    }
}
