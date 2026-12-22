pub(crate) mod record;

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::{Component, Path};

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use super::{RunCheck, RunId};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    NonemptyFiles(Vec<String>),
    Command {
        argv: Vec<String>,
        #[serde(default)]
        then: Vec<Vec<String>>,
        timeout_secs: NonZeroU32,
        #[serde(default, deserialize_with = "pattern")]
        stdout: Option<Regex>,
    },
    File {
        path: String,
        #[serde(default, deserialize_with = "present")]
        sha256: Option<String>,
        #[serde(default, deserialize_with = "present")]
        json: Option<JsonField>,
    },
    Url {
        url: String,
        status: u16,
        #[serde(default, deserialize_with = "pattern")]
        body: Option<Regex>,
    },
    ForgeChecks(Vec<String>),
    All(Vec<Condition>),
}

pub(crate) const MAX_ALL_CHECKS: usize = 4;

impl Condition {
    pub(crate) fn item_kind(&self) -> Option<&'static str> {
        match self {
            Self::Command { .. } => Some("command"),
            Self::File { .. } => Some("file"),
            Self::Url { .. } => Some("url"),
            Self::NonemptyFiles(_) | Self::ForgeChecks(_) | Self::All(_) => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonField {
    field: String,
    value: Value,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn pattern<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Regex>, D::Error> {
    let regex = Regex::new(&String::deserialize(d)?).map_err(de::Error::custom)?;
    if regex.is_match("") {
        return Err(de::Error::custom("a pattern must require some text"));
    }
    Ok(Some(regex))
}

fn relative(path: &str) -> bool {
    !path.trim().is_empty()
        && !path.contains('\0')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn command(argv: &[String]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or_default();
    !name.is_empty()
        && !program.contains(char::is_whitespace)
        && !argv.iter().any(|arg| arg.contains('\0'))
        && !matches!(
            name,
            "true"
                | ":"
                | "sh"
                | "bash"
                | "dash"
                | "ash"
                | "zsh"
                | "ksh"
                | "fish"
                | "csh"
                | "tcsh"
                | "env"
                | "busybox"
                | "pwsh"
                | "powershell"
                | "cmd.exe"
        )
}

pub fn parse_condition(text: &str) -> Result<Option<Condition>, String> {
    if !text.trim_start().starts_with('{') {
        return Ok(None);
    }
    let Ok(Value::Object(fields)) = serde_json::from_str(text) else {
        return Ok(None);
    };
    for (key, value) in &fields {
        if matches!(key.as_str(), "command" | "file" | "url") && !value.is_object() {
            return Err(format!("{key} needs an object"));
        }
        if key == "file" && value.get("json").is_some_and(|j| !j.is_object()) {
            return Err("json needs a field and value object".into());
        }
        if key == "all" && !value.is_array() {
            return Err(format!(
                "all needs 2 to {MAX_ALL_CHECKS} file or url checks"
            ));
        }
    }
    let condition: Condition = serde_json::from_str(text).map_err(|e| e.to_string())?;
    validate(&condition)?;
    Ok(Some(condition))
}

fn validate(condition: &Condition) -> Result<(), String> {
    match condition {
        Condition::NonemptyFiles(files)
            if files.is_empty() || !files.iter().all(|f| relative(f)) =>
        {
            return Err("nonempty_files needs relative file names".into());
        }
        Condition::Command { argv, then, .. }
            if !command(argv) || !then.iter().all(|args| command(args)) =>
        {
            return Err(
                "command needs an argv list starting with a test program, without a shell".into(),
            );
        }
        Condition::File { path, sha256, json } => {
            if !relative(path) {
                return Err("file needs a relative path within the task folder".into());
            }
            if sha256
                .as_ref()
                .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err("sha256 needs 64 hexadecimal digits".into());
            }
            if json.as_ref().is_some_and(|j| j.field.trim().is_empty()) {
                return Err("json needs a field name".into());
            }
        }
        Condition::Url { url, status, .. }
            if !(100..=599).contains(status)
                || !Url::parse(url)
                    .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) =>
        {
            return Err("url needs an HTTP or HTTPS address and an expected HTTP status".into());
        }
        Condition::ForgeChecks(names)
            if names.is_empty() || names.iter().any(|s| s.trim().is_empty()) =>
        {
            return Err("forge_checks needs the names of required checks".into());
        }
        Condition::All(items) => {
            if !(2..=MAX_ALL_CHECKS).contains(&items.len()) {
                return Err(format!(
                    "all needs 2 to {MAX_ALL_CHECKS} file or url checks"
                ));
            }
            for item in items {
                if !matches!(item, Condition::File { .. } | Condition::Url { .. }) {
                    return Err("all supports only file and url checks".into());
                }
                validate(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    pub check_id: Uuid,
    pub deadline: i64,
    pub spec: String,
    pub fingerprint: String,
    pub head: Option<String>,
}

pub fn fingerprint(spec: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(spec.as_bytes()))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub check_id: Uuid,
    pub fingerprint: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub observation: Reading,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reading {
    Command {
        #[serde(deserialize_with = "Option::deserialize")]
        exit_code: Option<i32>,
        stdout_matches: bool,
    },
    OfflineCommand {
        #[serde(deserialize_with = "Option::deserialize")]
        exit_code: Option<i32>,
        stdout_matches: bool,
        reason: String,
    },
    File {
        sha256: String,
        json_matches: bool,
    },
    Missing,
    Get {
        status: u16,
        body_matches: bool,
    },
    Unavailable {
        reason: String,
    },
}

impl Reading {
    pub fn with_network_failure(self, failure: Option<String>) -> Self {
        match (self, failure) {
            (
                Self::Command {
                    exit_code,
                    stdout_matches,
                },
                Some(reason),
            ) => Self::OfflineCommand {
                exit_code,
                stdout_matches,
                reason,
            },
            (Self::Unavailable { reason }, Some(failure)) => Self::Unavailable {
                reason: format!("{reason}. {failure}"),
            },
            (reading, _) => reading,
        }
    }
}

pub enum Observation<'a> {
    Node(&'a Reading),
    Uploads {
        named: &'a [String],
        bytes: &'a HashMap<String, i64>,
    },
    Command {
        argv: &'a [String],
        exit_code: Option<i32>,
        stdout: &'a str,
    },
    File {
        path: &'a str,
        bytes: &'a [u8],
    },
    Get {
        url: &'a str,
        status: u16,
        body: &'a str,
    },
    Forge {
        run: RunId,
        head: &'a str,
        checks: &'a [RunCheck],
    },
    All(&'a [Observation<'a>]),
    Unavailable(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed(String),
    Unavailable(String),
}

/// Keep output and file contents on the node, even when they contain worker secrets.
pub fn summarize(condition: &Condition, observation: &Observation<'_>) -> Reading {
    match (condition, observation) {
        (
            Condition::Command { argv, stdout, .. },
            Observation::Command {
                argv: ran,
                exit_code,
                stdout: text,
            },
        ) if argv.as_slice() == *ran => Reading::Command {
            exit_code: *exit_code,
            stdout_matches: stdout.as_ref().is_none_or(|p| p.is_match(text)),
        },
        (Condition::File { path, json, .. }, Observation::File { path: read, bytes })
            if path == *read =>
        {
            Reading::File {
                sha256: base16ct::lower::encode_string(&Sha256::digest(bytes)),
                json_matches: json.as_ref().is_none_or(|expected| {
                    serde_json::from_slice::<Value>(bytes)
                        .is_ok_and(|value| value.get(&expected.field) == Some(&expected.value))
                }),
            }
        }
        (
            Condition::Url { url, body, .. },
            Observation::Get {
                url: read,
                status,
                body: text,
            },
        ) if url == *read => Reading::Get {
            status: *status,
            body_matches: body.as_ref().is_none_or(|p| p.is_match(text)),
        },
        _ => Reading::Unavailable {
            reason: "no observation for this check".into(),
        },
    }
}

pub fn evaluate(condition: &Condition, observation: &Observation<'_>) -> Outcome {
    use Outcome::{Failed, Passed, Unavailable};
    match (condition, observation) {
        (_, Observation::Unavailable(reason)) => return Unavailable((*reason).into()),
        (Condition::NonemptyFiles(files), Observation::Uploads { named, bytes }) => {
            for file in files {
                if !named.contains(file) {
                    return Unavailable(format!("RESULT.md does not name {file}"));
                }
                match bytes.get(file) {
                    None => return Failed(format!("{file} was not uploaded")),
                    Some(n) if *n <= 0 => return Unavailable(format!("{file} is empty")),
                    _ => {}
                }
            }
        }
        (_, Observation::Command { .. } | Observation::File { .. } | Observation::Get { .. }) => {
            return evaluate(
                condition,
                &Observation::Node(&summarize(condition, observation)),
            );
        }
        (_, Observation::Node(Reading::Unavailable { reason })) => {
            return Unavailable(reason.clone());
        }
        (
            Condition::Command { .. },
            Observation::Node(
                reading @ (Reading::Command {
                    exit_code,
                    stdout_matches,
                }
                | Reading::OfflineCommand {
                    exit_code,
                    stdout_matches,
                    ..
                }),
            ),
        ) => {
            let mut why = match exit_code {
                Some(0) if *stdout_matches => return Passed,
                Some(0) => "the command output did not match".into(),
                Some(code) => format!("the checked command exited with code {code}"),
                None => "the checked command ended without an exit code".into(),
            };
            if let Reading::OfflineCommand { reason, .. } = reading {
                why.push_str(". ");
                why.push_str(reason);
            }
            return Failed(why);
        }
        (Condition::File { path, .. }, Observation::Node(Reading::Missing)) => {
            return Failed(format!("{path} is missing"));
        }
        (
            Condition::File { path, sha256, .. },
            Observation::Node(Reading::File {
                sha256: got,
                json_matches,
            }),
        ) => {
            if sha256
                .as_ref()
                .is_some_and(|hash| !hash.eq_ignore_ascii_case(got))
            {
                return Failed(format!("the SHA-256 of {path} did not match"));
            }
            if !json_matches {
                return Failed(format!("the JSON field in {path} did not match"));
            }
        }
        (
            Condition::Url { status, .. },
            Observation::Node(Reading::Get {
                status: got,
                body_matches,
            }),
        ) => {
            if status != got {
                return Failed(format!("GET returned {got}, expected {status}"));
            }
            if !body_matches {
                return Failed("the response body did not match".into());
            }
        }
        (Condition::ForgeChecks(names), Observation::Forge { run, head, checks }) => {
            if !super::branch::commit(head) {
                return Unavailable("no full commit ID".into());
            }
            let mut missing = None;
            for name in names {
                let Some(check) = checks
                    .iter()
                    .find(|c| c.run == *run && c.head == *head && c.name == *name)
                else {
                    missing.get_or_insert(name);
                    continue;
                };
                if !check.passed {
                    return Failed(format!("required check red: {name}"));
                }
            }
            if let Some(name) = missing {
                return Unavailable(format!(
                    "no result for Forge check {name} on this run and commit"
                ));
            }
        }
        (Condition::All(checks), Observation::All(observations)) => {
            if checks.len() != observations.len() {
                return Unavailable("no observation for this check".into());
            }
            let mut failed = Vec::new();
            let mut unavailable = Vec::new();
            for (check, obs) in checks.iter().zip(*observations) {
                match evaluate(check, obs) {
                    Passed => {}
                    Failed(why) => failed.push(why),
                    Unavailable(why) => unavailable.push(why),
                }
            }
            if !failed.is_empty() {
                return Failed(failed.join("; "));
            }
            if !unavailable.is_empty() {
                return Unavailable(unavailable.join("; "));
            }
        }
        _ => return Unavailable("no observation for this check".into()),
    }
    Passed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &str) -> Condition {
        parse_condition(raw).unwrap().unwrap()
    }

    #[test]
    fn only_a_successful_execution_of_the_requested_command_can_pass() {
        let check =
            read(r#"{"command":{"argv":["make","test"],"timeout_secs":30,"stdout":"^ok$"}}"#);
        let argv = ["make", "test"].map(String::from);
        let result = |exit_code, stdout| {
            evaluate(
                &check,
                &Observation::Command {
                    argv: &argv,
                    exit_code,
                    stdout,
                },
            )
        };
        assert_eq!(result(Some(0), "ok"), Outcome::Passed);
        assert!(matches!(result(Some(0), "failed"), Outcome::Failed(_)));
        assert!(matches!(result(Some(2), "ok"), Outcome::Failed(_)));
        let Outcome::Failed(reason) = result(Some(23), "private output") else {
            panic!("nonzero command must fail");
        };
        assert!(reason.contains("23"), "{reason}");
        assert!(!reason.contains("private output"));
        assert_ne!(result(None, "ok"), result(Some(23), "ok"));
        assert!(matches!(result(None, "ok"), Outcome::Failed(_)));
        let other = Observation::Command {
            argv: &["make".into()],
            exit_code: Some(0),
            stdout: "ok",
        };
        assert!(matches!(evaluate(&check, &other), Outcome::Unavailable(_)));
        for why in ["time limit", "missing tool", "unreachable address"] {
            assert_eq!(
                evaluate(&check, &Observation::Unavailable(why)),
                Outcome::Unavailable(why.into())
            );
        }
    }

    #[test]
    fn a_file_must_match_its_path_digest_and_explicit_json_value() {
        let check = read(r#"{"file":{"path":"data","json":{"field":"price","value":null}}}"#);
        let file = |bytes: &[u8]| {
            evaluate(
                &check,
                &Observation::File {
                    path: "data",
                    bytes,
                },
            )
        };
        assert_eq!(file(br#"{"price":null}"#), Outcome::Passed);
        assert!(matches!(file(b"{}"), Outcome::Failed(_)));
        assert!(matches!(file(br#"{"price":0}"#), Outcome::Failed(_)));
        assert!(matches!(file(b"invalid"), Outcome::Failed(_)));
        let digest = read(
            r#"{"file":{"path":"data","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}}"#,
        );
        let data = |path: &str, bytes: &[u8]| evaluate(&digest, &Observation::File { path, bytes });
        assert_eq!(data("data", b"abc"), Outcome::Passed);
        assert!(matches!(data("data", b"ab"), Outcome::Failed(_)));
        assert!(matches!(data("other", b"abc"), Outcome::Unavailable(_)));
    }

    #[test]
    fn a_get_requires_the_expected_status_and_body() {
        let check = read(r#"{"url":{"url":"https://example.org/","status":200,"body":"ready"}}"#);
        let get = |status, body| {
            evaluate(
                &check,
                &Observation::Get {
                    url: "https://example.org/",
                    status,
                    body,
                },
            )
        };
        assert_eq!(get(200, "ready"), Outcome::Passed);
        assert!(matches!(get(503, "ready"), Outcome::Failed(_)));
        assert!(matches!(get(200, "waiting"), Outcome::Failed(_)));
        assert!(matches!(
            evaluate(&check, &Observation::Unavailable("connection refused")),
            Outcome::Unavailable(_)
        ));
    }

    #[test]
    fn a_forge_check_belongs_to_one_run_at_one_full_commit() {
        let condition = read(r#"{"forge_checks":["tests"]}"#);
        let run = RunId(Uuid::new_v4());
        let head = "a".repeat(40);
        let mut record = RunCheck {
            run,
            head: head.clone(),
            name: "tests".into(),
            passed: true,
            detail: None,
            at: 0,
            base_tip: None,
        };
        let verdict = |checks: &[RunCheck]| {
            evaluate(
                &condition,
                &Observation::Forge {
                    run,
                    head: &head,
                    checks,
                },
            )
        };
        assert!(matches!(verdict(&[]), Outcome::Unavailable(_)));
        assert_eq!(verdict(std::slice::from_ref(&record)), Outcome::Passed);
        record.passed = false;
        let both = read(r#"{"forge_checks":["lint","tests"]}"#);
        assert_eq!(
            evaluate(
                &both,
                &Observation::Forge {
                    run,
                    head: &head,
                    checks: std::slice::from_ref(&record)
                }
            ),
            Outcome::Failed("required check red: tests".into())
        );
        assert!(matches!(
            verdict(std::slice::from_ref(&record)),
            Outcome::Failed(_)
        ));
        record.passed = true;
        record.run = RunId(Uuid::new_v4());
        assert!(matches!(
            verdict(std::slice::from_ref(&record)),
            Outcome::Unavailable(_)
        ));
        record.run = run;
        record.head = "b".repeat(40);
        assert!(matches!(verdict(&[record]), Outcome::Unavailable(_)));
    }

    #[test]
    fn all_requires_each_typed_check_and_rejects_failure_even_when_another_is_unreachable() {
        let condition = read(
            r#"{"all":[{"file":{"path":"report.json","json":{"field":"ready","value":true}}},{"url":{"url":"https://example.org/status","status":200,"body":"ready"}}]}"#,
        );
        let file_ok = Reading::File {
            sha256: "a".repeat(64),
            json_matches: true,
        };
        let file_bad = Reading::File {
            sha256: "a".repeat(64),
            json_matches: false,
        };
        let page_ok = Reading::Get {
            status: 200,
            body_matches: true,
        };
        let page_down = Reading::Unavailable {
            reason: "connection refused".into(),
        };
        let eval = |first: &Reading, second: &Reading| {
            let obs = [Observation::Node(first), Observation::Node(second)];
            evaluate(&condition, &Observation::All(&obs))
        };
        assert_eq!(eval(&file_ok, &page_ok), Outcome::Passed);
        assert!(matches!(eval(&file_bad, &page_down), Outcome::Failed(_)));
        assert!(matches!(
            eval(&file_ok, &page_down),
            Outcome::Unavailable(_)
        ));
        assert!(matches!(
            eval(
                &file_ok,
                &Reading::Get {
                    status: 503,
                    body_matches: true
                }
            ),
            Outcome::Failed(_)
        ));
        assert!(matches!(
            eval(
                &page_down,
                &Reading::Get {
                    status: 503,
                    body_matches: true
                }
            ),
            Outcome::Failed(_)
        ));
        assert!(matches!(
            evaluate(
                &condition,
                &Observation::All(&[Observation::Node(&file_ok)])
            ),
            Outcome::Unavailable(_)
        ));
        assert!(parse_condition(r#"{"all":[{"file":{"path":"report.json"}}]}"#).is_err());
        assert!(
            parse_condition(r#"{"all":[{"file":{"path":"a"}},{"nonempty_files":["a"]}]}"#).is_err()
        );
        assert!(
            parse_condition(
                r#"{"all":[{"file":{"path":"a"}},{"file":{"path":"b"}},{"file":{"path":"c"}},{"file":{"path":"d"}},{"file":{"path":"e"}}]}"#
            )
            .is_err()
        );
    }
}
