// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The settings document: how a merge patch (RFC 7396) changes it, what it may hold and what differs
//! between two versions. The engine keeps the versions.

use crate::json::Json;

mod check;
pub(crate) use check::{Fault, check};

/// The limits on paid work while the owner has set none, in millionths of the currency.
const SPENDING: [(&str, i64); 3] = [
    ("day", 120_000_000),
    ("month", 600_000_000),
    ("margin_percent", 50),
];

pub(crate) fn spending(document: &Json) -> Json {
    let default = || Json::object(SPENDING.map(|(name, amount)| (name, amount.into())));
    document.get("spending").cloned().unwrap_or_else(default)
}

/// The entries of the document. This core keeps them, and no part of it follows one yet.
pub(crate) fn warnings(document: &Json) -> Vec<Json> {
    let message = "This core keeps the setting but does not act on it yet.";
    let names = fields(document).iter().map(|(name, _)| name.as_str());
    let warn = |name: &str| Json::object([("path", name.into()), ("message", message.into())]);
    names.map(warn).collect()
}

fn fields(value: &Json) -> &[(String, Json)] {
    match value {
        Json::Object(fields) => fields,
        _ => &[],
    }
}

/// The document after the patch, as the journal keeps it.
pub(crate) fn patched(document: &Json, patch: &Json) -> String {
    let mut document = document.clone();
    merge(&mut document, patch);
    sort(&mut document);
    document.to_string()
}

fn merge(target: &mut Json, patch: &Json) {
    let Json::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !matches!(target, Json::Object(_)) {
        *target = Json::object([]);
    }
    let Json::Object(target) = target else {
        return;
    };
    for (name, value) in patch {
        let at = target.iter().position(|(known, _)| known == name);
        if *value == Json::Null {
            at.map(|at| target.remove(at));
            continue;
        }
        let at = at.unwrap_or_else(|| {
            target.push((name.clone(), Json::Null));
            target.len() - 1
        });
        merge(&mut target[at].1, value);
    }
}

/// The order of an object's fields means nothing, so it must not look like a change either.
fn sort(value: &mut Json) {
    match value {
        Json::Object(fields) => {
            fields.sort_by(|(a, _), (b, _)| a.cmp(b));
            fields.iter_mut().for_each(|(_, value)| sort(value));
        }
        Json::List(items) => items.iter_mut().for_each(sort),
        _ => {}
    }
}

/// Every value that differs, as the contract's `Change`.
pub(crate) fn changes(old: &Json, new: &Json) -> Vec<Json> {
    let (was, is) = (leaves(old), leaves(new));
    let find = |all: &[(Vec<&str>, &Json)], path: &[&str]| {
        let found = all.iter().find(|(other, _)| other == path);
        found.map(|(_, value)| (*value).clone())
    };
    let added = is.iter().filter(|(path, _)| find(&was, path).is_none());
    let paths = was.iter().chain(added).map(|(path, _)| path);
    let change = |path: &Vec<&str>| {
        let (from, to) = (find(&was, path), find(&is, path));
        (from != to).then(|| {
            Json::object([
                ("path", path.join(".").into()),
                ("from", from.into()),
                ("to", to.into()),
            ])
        })
    };
    paths.filter_map(change).collect()
}

/// Values by their path. A list or an empty object is one value.
fn leaves(value: &Json) -> Vec<(Vec<&str>, &Json)> {
    let mut found = vec![];
    for (name, value) in fields(value) {
        if fields(value).is_empty() {
            found.push((vec![name.as_str()], value));
        }
        for (mut path, leaf) in leaves(value) {
            path.insert(0, name);
            found.push((path, leaf));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_merges_as_rfc_7396_says() {
        for (document, patch, wanted) in [
            (r#"{"a":"b"}"#, r#"{"a":"c"}"#, r#"{"a":"c"}"#),
            (r#"{"a":"b"}"#, r#"{"b":"c"}"#, r#"{"a":"b","b":"c"}"#),
            (r#"{"a":"b","b":"c"}"#, r#"{"a":null}"#, r#"{"b":"c"}"#),
            (r#"{"a":["b"]}"#, r#"{"a":"c"}"#, r#"{"a":"c"}"#),
            (
                r#"{"a":{"b":"c"}}"#,
                r#"{"a":{"b":"d","c":null}}"#,
                r#"{"a":{"b":"d"}}"#,
            ),
            (r#"{"a":[{"b":"c"}]}"#, r#"{"a":[1]}"#, r#"{"a":[1]}"#),
            (r#"{"e":null}"#, r#"{"a":1}"#, r#"{"a":1,"e":null}"#),
            ("{}", r#"{"a":{"bb":{"ccc":null}}}"#, r#"{"a":{"bb":{}}}"#),
        ] {
            let [document, patch] = [document, patch].map(|text| Json::parse(text).unwrap());
            assert_eq!(patched(&document, &patch), wanted);
        }
    }

    #[test]
    fn a_name_with_a_dot_is_not_taken_for_a_path() {
        let [old, new] = [r#"{"a.b":1,"c":{}}"#, r#"{"a":{"b":1},"c":{}}"#]
            .map(|text| Json::parse(text).unwrap());
        let found = Json::from(changes(&old, &new)).to_string();
        let wanted = r#"[{"path":"a.b","from":1,"to":null},{"path":"a.b","from":null,"to":1}]"#;
        assert_eq!(found, wanted);
        assert!(changes(&old, &old).is_empty());
    }
}
