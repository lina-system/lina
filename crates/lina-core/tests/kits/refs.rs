//! The library's references read both ways over the kits this build ships: every link leads somewhere, and a change
//! reaches exactly the kits whose runs hold it, or everything when that cannot be told.

use std::collections::BTreeSet;
use std::path::Path;

use lina_core::kits;
use lina_core::kits::refs::{Impact, Library};

fn library() -> Library {
    Library::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library")).unwrap()
}

fn made(pages: &[(&str, &str)]) -> Library {
    Library::of(
        pages
            .iter()
            .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec())),
    )
}

fn reached(impact: &Impact) -> Vec<&str> {
    impact.kits.iter().map(String::as_str).collect()
}

fn every_kit() -> Vec<&'static str> {
    let mut every: Vec<&str> = kits::bundled()
        .iter()
        .map(|kit| kit.kind.as_str())
        .collect();
    every.push("other");
    every.sort_unstable();
    every
}

#[test]
fn every_reference_in_the_library_leads_somewhere() {
    let broken = library().broken(kits::bundled());
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

#[test]
fn a_reference_to_a_skill_that_is_gone_or_never_given_is_broken() {
    let page = "Read [health](../operations-health/SKILL.md), [gone](../gone/SKILL.md), **principle-old-rule** and \
                [recall](../recall/SKILL.md). A skill is at [its page](../<name>/SKILL.md).";
    let library = made(&[
        ("skills/operations-change/SKILL.md", page),
        ("skills/operations-health/SKILL.md", "Check."),
        ("skills/recall/SKILL.md", "Recall."),
    ]);
    assert_eq!(
        library.broken(kits::bundled()),
        [
            "skills/operations-change/SKILL.md names principle-old-rule, which is no skill",
            "skills/operations-change/SKILL.md links to ../gone/SKILL.md, which is not there",
            "skills/operations-change/SKILL.md links to recall, which no operations run is given with operations-change",
        ]
    );
}

#[test]
fn a_shared_principle_reaches_the_kits_that_hold_it_and_their_checks() {
    let library = library();
    let impact = |skill: &str| {
        let path = format!("library/skills/{skill}/SKILL.md");
        library.impact(&[&path], kits::bundled())
    };
    let shared = impact("principle-prove-it-works");
    assert_eq!(reached(&shared), ["code", "operations", "other"]);
    assert!(shared.skills.contains("operations-change"), "{shared:?}");
    let check = "library/skills/operations-health/scripts/check.mjs";
    assert!(shared.checks.contains(check), "{shared:?}");
    assert!(shared.everything.is_empty(), "{shared:?}");

    let own = impact("principle-fix-root-causes");
    assert_eq!(reached(&own), ["code"]);
    assert!(!own.checks.contains(check), "{own:?}");
    assert_eq!(reached(&impact("sourcechk")), ["code", "research"]);
}

#[test]
fn a_manifest_reaches_its_kit_and_the_one_that_lists_the_rest() {
    let impact = library().impact(&["library/kits/image/manifest.yaml"], kits::bundled());
    assert_eq!(reached(&impact), ["code", "image"]);
    let sample = library().impact(&["library/kits/image/config.sample.yaml"], kits::bundled());
    assert_eq!(reached(&sample), ["image"]);
}

#[test]
fn a_change_whose_readers_cannot_be_told_reaches_everything() {
    let library = library();
    for path in [
        "library/base/how-lina-works.md",
        "library/workers/lead.md",
        "library/scenarios/new.yaml",
        "library/skills",
    ] {
        let impact = library.impact(&[path], kits::bundled());
        assert_eq!(reached(&impact), every_kit(), "{path}");
        assert_eq!(impact.everything.len(), 1, "{path}");
    }
}

#[test]
fn a_page_that_builds_paths_from_a_placeholder_counts_as_naming_the_changed_skill() {
    let library = made(&[
        ("skills/tdd/SKILL.md", "Test first."),
        (
            "skills/open/SKILL.md",
            "Skills live at `../<name>/SKILL.md`.",
        ),
        ("skills/above/SKILL.md", "Start with **open**."),
        ("skills/apart/SKILL.md", "Nothing here."),
    ]);
    let impact = library.impact(&["library/skills/tdd/SKILL.md"], kits::bundled());
    let skills = ["above", "open", "tdd"].map(str::to_owned);
    assert_eq!(impact.skills, BTreeSet::from(skills));
}

#[test]
fn a_removed_skill_still_reaches_the_pages_that_name_it() {
    let library = made(&[
        ("skills/caller/SKILL.md", "Then run **retired**."),
        ("kits/code/adapter.md", "Skip `retired`."),
    ]);
    let impact = library.impact(&["library/skills/retired/SKILL.md"], kits::bundled());
    assert!(impact.skills.contains("caller"), "{impact:?}");
    assert!(impact.pages.contains("kits/code/adapter.md"), "{impact:?}");
}

/// Principles whose description says when they apply and leaves what to do to the page.
const WHEN_ONLY: [&str; 3] = [
    "principle-model-the-domain",
    "principle-never-block-on-the-human",
    "principle-redesign-from-first-principles",
];

#[test]
fn each_of_the_24_principles_is_offered_alone_and_keeps_what_it_asks_for() {
    let code = library().offer("code", &[], kits::bundled()).unwrap();
    let principles: Vec<(&String, &String)> = code
        .offered
        .iter()
        .filter(|(name, _)| name.starts_with("principle-"))
        .collect();
    assert_eq!(principles.len(), 24);
    for (name, line) in principles {
        let (when, what) = line.split_once(". ").unwrap_or((line, ""));
        assert!(when.starts_with("Apply "), "{name}: {line}");
        assert!(
            !what.is_empty() || WHEN_ONLY.contains(&name.as_str()),
            "{name} lost what it asks for: {line}"
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/skills");
        let page = std::fs::read_to_string(root.join(name).join("SKILL.md")).unwrap();
        let body = page.splitn(3, "---\n").nth(2).unwrap_or_default();
        let says = |line: &&str| !line.trim().is_empty() && !line.starts_with('#');
        assert!(
            body.lines().any(|line| says(&line)),
            "{name} is a title only"
        );
    }
}

#[test]
fn opening_a_skill_at_a_step_adds_what_it_names_and_the_rest_stays_held() {
    let library = made(&[
        (
            "skills/operations-change/SKILL.md",
            "Then **operations-health**.",
        ),
        (
            "skills/operations-health/SKILL.md",
            "---\ndescription: Apply after a change. Compare.\n---\nSee `blast-radius` and `tdd`.",
        ),
        (
            "skills/blast-radius/SKILL.md",
            "---\ndescription: Apply before a change.\n---\n",
        ),
        ("skills/tdd/SKILL.md", "Test first."),
    ]);
    let offer = |opened: &[&str]| {
        let opened: Vec<String> = opened.iter().map(|name| (*name).to_owned()).collect();
        library
            .offer("operations", &opened, kits::bundled())
            .unwrap()
    };
    let first = offer(&[]);
    assert_eq!(
        first.offered.keys().collect::<Vec<_>>(),
        ["operations-health"]
    );
    assert_eq!(
        first.offered["operations-health"],
        "Apply after a change. Compare."
    );
    assert!(first.held.contains("blast-radius"), "{first:?}");
    let next = offer(&["operations-health"]);
    assert_eq!(next.offered.keys().collect::<Vec<_>>(), ["blast-radius"]);
    assert_eq!(next.withheld, BTreeSet::from(["tdd".to_owned()]));
}

#[test]
fn a_look_at_health_is_given_no_way_to_change_a_service() {
    let look = ["operations-health".to_owned()];
    let offer = library().offer("other", &look, kits::bundled()).unwrap();
    let given = |name: &str| {
        offer.open.contains(name) || offer.offered.contains_key(name) || offer.held.contains(name)
    };
    assert!(given("operations-health"));
    assert!(!given("operations-change"), "{offer:?}");
    assert_eq!(library().offer("no-such-kind", &[], kits::bundled()), None);
}
