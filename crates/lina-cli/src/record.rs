//! The decision record that `lina --print-entry` prints.

use std::path::Path;

use serde::Serialize;

use crate::family::{Decision, Route};
use crate::{Cause, Impl};

#[derive(Debug, Serialize)]
pub struct Record<'a> {
    pub entry: &'static str,
    pub build_sha: &'a str,
    pub target: &'a str,
    #[serde(rename = "impl")]
    pub implementation: Impl,
    pub family: Option<&'a str>,
    pub cause: Cause,
    pub home: Option<String>,
    pub python_entry: String,
}

impl<'a> Record<'a> {
    pub fn new(
        decision: &Decision<'a>,
        build_sha: &'a str,
        target: &'a str,
        python_entry: &Path,
    ) -> Self {
        Self {
            entry: "rust",
            build_sha,
            target,
            implementation: match decision.route {
                Route::Python => Impl::Python,
                Route::Rust(_) => Impl::Rust,
            },
            family: decision.family,
            cause: decision.cause,
            home: decision
                .home
                .as_ref()
                .map(|home| home.to_string_lossy().into_owned()),
            python_entry: python_entry.to_string_lossy().into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/fixtures/entry_records.jsonl` is the shared contract fixture: the Python model must
    /// accept every line, and the entry must print exactly these bytes.
    #[test]
    fn records_serialise_to_the_shared_fixture() {
        let home = Some("/home/u/.lina");
        let work = Some("/home/u/.lina/profiles/work");
        let rows = [
            (Impl::Python, None, Cause::LauncherSwitch, None),
            (Impl::Python, None, Cause::Env, None),
            (Impl::Python, None, Cause::Default, home),
            (Impl::Python, Some("logs"), Cause::Default, home),
            (Impl::Python, Some("logs"), Cause::Selector, work),
            (Impl::Rust, Some("logs"), Cause::Selector, work),
            (Impl::Python, None, Cause::Unported, home),
            (Impl::Python, Some("config"), Cause::Gate, home),
            (Impl::Python, None, Cause::InstallBusy, home),
            (Impl::Python, None, Cause::BuildMismatch, home),
            (Impl::Python, None, Cause::HomeUndecided, None),
            (Impl::Python, None, Cause::ConfigUnreadable, home),
        ];
        let printed: Vec<String> = rows
            .into_iter()
            .map(|(implementation, family, cause, home)| {
                serde_json::to_string(&Record {
                    entry: "rust",
                    build_sha: "0123456789abcdef0123456789abcdef01234567",
                    target: "linux-x64",
                    implementation,
                    family,
                    cause,
                    home: home.map(str::to_owned),
                    python_entry: "/opt/lina/.hermes/bin/hermes".to_owned(),
                })
                .unwrap()
            })
            .collect();
        let fixture: Vec<&str> = include_str!("../tests/fixtures/entry_records.jsonl")
            .lines()
            .collect();
        assert_eq!(printed, fixture);
    }
}
