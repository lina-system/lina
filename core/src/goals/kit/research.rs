//! The research kit (#539): its skills and prompt for a worker run, the owner's config, and the core's rerun of the
//! kit's proof, the pinned `sourcechk` check, on the files a run uploaded.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::rerun::{Check, Verdict};
use super::{Kit, assemble, manifest};
use crate::goals::run_skills::{Folder, GatherError};
use crate::kits::{self, Text};

const SAMPLE: &str = include_str!("../../../../toolbox/kits/research/config.sample.yaml");
/// Calls the pinned check with the core's read path: the run's own copies of its sources.
const DRIVER: &str = include_str!("research/rerun.mjs");

/// How long the core waits for one rerun of the check.
pub const RERUN_LIMIT: Duration = Duration::from_secs(60);

fn kit() -> &'static kits::Manifest {
    manifest("research")
}

/// Whether a task naming the skills `named` is research work. A task's kind in the store is `code` or `other`, so a
/// task other than code that names the kit's entry skill is the kit's to run.
pub fn asked(named: &[String]) -> bool {
    kit()
        .skills
        .entry
        .iter()
        .any(|entry| named.iter().any(|n| n == entry.as_str()))
}

/// The entry skills open the prompt, followed by the owner's preferred sources. A named skill the manifest does not
/// give, such as another kit's entry, is refused.
pub fn research(folder: &Folder, named: &[String], config: &Config) -> Result<Kit, GatherError> {
    let (skills, mut prompt) = assemble(&kit().skills, folder, named)?;
    if !config.sources.preferred.is_empty() {
        prompt.push_str("The owner's preferred sources, to search first:\n");
        for source in &config.sources.preferred {
            prompt.push_str("- ");
            prompt.push_str(source.as_str());
            prompt.push('\n');
        }
    }
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

/// The owner's config, in the shape of `toolbox/kits/research/config.sample.yaml`. It chooses only within the
/// manifest: every key is known, so a config that adds a host, paid tool, secret name or permission does not parse.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub sources: Sources,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    /// Documents or sites to search first. Naming one grants no read, sign-in or spend.
    pub preferred: Vec<Preferred>,
}

/// One line naming a document or site, written as a YAML string. An address is http or https and carries no sign-in.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Text")]
pub struct Preferred(String);

impl Preferred {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Text> for Preferred {
    type Error = &'static str;

    fn try_from(Text(text): Text) -> Result<Self, Self::Error> {
        let text = text.trim();
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err("a preferred source is one line naming a document or site");
        }
        // A title may hold a colon ("Harbor Town: water"), which parses as an opaque URL. An address is a URL with a
        // known scheme, such as file:, or with a host.
        if let Ok(url) = url::Url::parse(text)
            && (url.is_special() || !url.cannot_be_a_base())
            && !(matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none())
        {
            return Err("a preferred address is http or https and carries no sign-in");
        }
        Ok(Preferred(text.to_owned()))
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, serde_norway::Error> {
        serde_norway::from_str(text)
    }

    /// Reads the owner's research kit config from `public.settings`. Returns the sample when unset.
    pub fn from_settings(settings: &Value) -> Result<Config, serde_json::Error> {
        match settings.pointer("/kits/research") {
            None | Some(Value::Null) => Ok(Config::sample().clone()),
            Some(value) => serde_json::from_value(value.clone()),
        }
    }

    /// The sample config the kit ships, which a run is given until the owner keeps one in core storage.
    pub fn sample() -> &'static Config {
        static SAMPLE_CONFIG: LazyLock<Config> = LazyLock::new(|| {
            Config::parse(SAMPLE)
                .expect("toolbox/kits/research/config.sample.yaml is compiled in and checked by the kit tests")
        });
        &SAMPLE_CONFIG
    }
}

fn check() -> Check {
    Check {
        kit: kit(),
        driver: Some(DRIVER),
        failed: unverified,
    }
}

/// Reruns the kit's proof, the pinned `sourcechk` check, on a run's uploads. A failed check gives each claim it did
/// not verify, as `<claim>: <why>` or `<claim> on <source>: <why>`.
pub async fn rerun(
    skills: &Folder,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    check().rerun(skills, uploaded, limit).await
}

/// The kit's rerun proof, a script's path in the folder of one of its skills: `sourcechk/scripts/check.mjs`.
pub fn checker() -> &'static str {
    check().script()
}

/// How many sources and claims a run's `sources.json` lists. The check refuses a file it cannot parse or that uses
/// an id twice, so after a pass these are the sources it was given and the claims it verified.
pub fn listed(sources_file: &[u8]) -> (usize, usize) {
    let file: Value = serde_json::from_slice(sources_file).unwrap_or(Value::Null);
    let count = |key: &str| file[key].as_array().map_or(0, Vec::len);
    (count("sources"), count("claims"))
}

/// Each claim the check did not verify, with why: a source that did not open, a quote not in its source, a computed
/// value that differs, or a key claim that does not stand.
fn unverified(out: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let unopened: BTreeMap<String, String> = out["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["opens"] != Value::Bool(true))
        .map(|s| (text(&s["id"]), text(&s["reason"])))
        .collect();
    let mut reasons = Vec::new();
    for claim in out["claims"].as_array().into_iter().flatten() {
        let id = text(&claim["id"]);
        match claim["verdict"].as_str() {
            Some("verified") => continue,
            Some("unverified") => {
                reasons.push(format!("{id}: no evidence"));
                continue;
            }
            _ => {}
        }
        let before = reasons.len();
        for evidence in claim["evidence"].as_array().into_iter().flatten() {
            if evidence["found"] == Value::Bool(true) {
                continue;
            }
            let source = text(&evidence["source"]);
            let why = unopened
                .get(&source)
                .cloned()
                .unwrap_or_else(|| text(&evidence["reason"]));
            reasons.push(format!("{id} on {source}: {why}"));
        }
        if claim["calc"]["matches"] == Value::Bool(false) {
            reasons.push(format!(
                "{id}: the value {} differs from the computed {}",
                claim["calc"]["claimed"], claim["calc"]["computed"]
            ));
        }
        for why in claim["reasons"].as_array().into_iter().flatten() {
            reasons.push(format!("{id}: {}", text(why)));
        }
        if reasons.len() == before {
            reasons.push(format!("{id}: failed"));
        }
    }
    reasons
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use uuid::Uuid;

    use super::super::rerun::{REASON_CHARS, REASONS, Staged, bounded, stage};
    use super::*;

    fn library() -> Folder {
        Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")).unwrap()
    }

    fn sources(capture: &str) -> String {
        serde_json::json!({
            "sources": [{"id": "s1", "title": "Harbor Town Water Report", "url": "https://reports.example/water",
                "published_on": null, "period_start": null, "period_end": null,
                "read_at": "2026-12-10T09:30:00+09:00", "capture": capture}],
            "claims": [{"id": "c1", "evidence": [{"source": "s1", "quote": "Rainfall in 2024 was 1,240 mm", "value": "1,240"}]}]
        })
        .to_string()
    }

    /// The driver on a result folder built by hand, which the staging never builds: a copy that is a link.
    async fn on_folder(build: impl FnOnce(&Path)) -> Verdict {
        let root =
            std::env::temp_dir().join(format!("lina-rerun-test-{}", Uuid::new_v4().simple()));
        let staged = Staged(root.clone());
        let skill = library()
            .gather(&["sourcechk".to_owned()], |_, _| true)
            .unwrap()
            .skills
            .remove(0)
            .files;
        stage(&root, &skill, Some(DRIVER), &BTreeMap::new()).unwrap();
        fs::write(
            root.join("result/report.md"),
            "| Harbor Town Water Report | unknown | unknown | 2026-12-10 |\n",
        )
        .unwrap();
        build(&root);
        check()
            .run(
                &staged.0,
                &root.join("skill/scripts/check.mjs"),
                RERUN_LIMIT,
            )
            .await
    }

    #[tokio::test]
    async fn a_copy_that_links_out_of_the_result_folder_does_not_open() {
        let page = "<p>Rainfall in 2024 was 1,240 mm</p>";
        let inside = on_folder(|root| {
            fs::write(root.join("result/page.html"), page).unwrap();
            fs::write(root.join("result/sources.json"), sources("page.html")).unwrap();
        })
        .await;
        assert_eq!(inside, Verdict::Passed);
        let linked = on_folder(|root| {
            fs::write(root.join("outside.html"), page).unwrap();
            symlink(root.join("outside.html"), root.join("result/page.html")).unwrap();
            fs::write(root.join("result/sources.json"), sources("page.html")).unwrap();
        })
        .await;
        assert_eq!(
            linked,
            Verdict::Failed(vec![
                "c1 on s1: did not open: the copy is not a file inside the result folder".into()
            ])
        );
    }

    #[test]
    fn the_reasons_of_a_failed_check_are_bounded() {
        let id = "c".repeat(10_000);
        let claims: Vec<Value> = (0..200)
            .map(|_| serde_json::json!({"id": id, "verdict": "unverified"}))
            .collect();
        let reasons = bounded(unverified(
            &serde_json::json!({"result": "failed", "claims": claims}),
        ));
        assert_eq!(reasons.len(), REASONS + 1);
        assert_eq!(reasons[REASONS], "and 150 more");
        assert!(
            reasons
                .iter()
                .all(|r| r.chars().count() <= REASON_CHARS + 3)
        );
    }
}
