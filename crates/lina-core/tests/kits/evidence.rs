//! A result stands only while what it was run on is the same. A change reaches the results it can be told to reach, and
//! every result when that cannot be told.

use std::collections::{BTreeMap, BTreeSet};

use lina_core::kits;
use lina_core::kits::evidence::{Evidence, Ran, Standing};
use lina_core::kits::refs::Library;

const PAGES: [(&str, &str); 6] = [
    (
        "skills/principle-prove-it-works/SKILL.md",
        "Check the real thing.",
    ),
    (
        "skills/operations-change/SKILL.md",
        "Follow **principle-prove-it-works**.",
    ),
    ("skills/research-report/SKILL.md", "Cite each source."),
    ("skills/sourcechk/SKILL.md", "Open each source."),
    ("base/rules.md", "Be plain."),
    ("kits/README.md", "Kits."),
];

/// The library of `PAGES` with `edits` made: a page's new text, or none for a page that is gone.
fn library(edits: &[(&str, Option<&str>)]) -> Library {
    let mut pages: BTreeMap<&str, &str> = PAGES.into();
    for (path, text) in edits {
        match text {
            Some(text) => pages.insert(path, text),
            None => pages.remove(path),
        };
    }
    Library::of(
        pages
            .into_iter()
            .map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())),
    )
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn now(conditions: &[(&str, &str)]) -> BTreeMap<String, String> {
    conditions
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn ran(check: &str, skills: &[&str], kits: &[&str], conditions: &[(&str, &str)]) -> Ran {
    Ran {
        check: check.to_owned(),
        passed: true,
        skills: set(skills),
        kits: set(kits),
        conditions: now(conditions),
    }
}

const RESTART: (&str, &str) = ("permission to restart", "granted");
const PRICES: (&str, &str) = ("price list", "revision 1");

fn evidence() -> Evidence {
    let results = vec![
        ran("restart", &["operations-change"], &[], &[RESTART]),
        ran("report", &["research-report"], &["research"], &[PRICES]),
    ];
    Evidence::of(results, &library(&[]))
}

fn again(standing: &Standing) -> Vec<&str> {
    standing
        .again
        .iter()
        .map(|again| again.check.as_str())
        .collect()
}

fn against(edits: &[(&str, Option<&str>)], conditions: &[(&str, &str)]) -> Standing {
    evidence().against(&library(edits), &now(conditions), kits::bundled())
}

#[test]
fn a_result_stands_while_the_library_and_its_conditions_are_the_same() {
    let same = against(&[], &[RESTART, PRICES]);
    assert_eq!(same.stands, ["restart", "report"]);
    let unread = against(
        &[("kits/README.md", Some("Kits, again."))],
        &[RESTART, PRICES],
    );
    assert_eq!(unread.again, []);
}

#[test]
fn a_changed_or_removed_page_reaches_the_results_that_lead_to_it_and_no_other() {
    for text in [Some("Check it twice."), None] {
        let shared = against(
            &[("skills/principle-prove-it-works/SKILL.md", text)],
            &[RESTART, PRICES],
        );
        assert_eq!(again(&shared), ["restart"], "{shared:?}");
        assert_eq!(shared.stands, ["report"]);
    }
    let kit = against(
        &[("skills/sourcechk/SKILL.md", Some("Open two."))],
        &[RESTART, PRICES],
    );
    assert_eq!(again(&kit), ["report"]);
}

#[test]
fn a_withdrawn_permission_or_a_new_source_reaches_the_result_run_under_it() {
    let withdrawn = against(&[], &[(RESTART.0, "withdrawn"), PRICES]);
    assert_eq!(again(&withdrawn), ["restart"]);
    assert_eq!(
        withdrawn.again[0].why,
        ["permission to restart was granted and is withdrawn"]
    );
    let source = against(&[], &[RESTART, (PRICES.0, "revision 2")]);
    assert_eq!(again(&source), ["report"]);
    let unknown = against(&[], &[RESTART]);
    assert_eq!(again(&unknown), ["report"]);
}

#[test]
fn a_change_whose_reach_cannot_be_told_reaches_every_result() {
    let both = ["restart", "report"];
    let base = against(&[("base/rules.md", Some("Be brief."))], &[RESTART, PRICES]);
    assert_eq!(again(&base), both);
    let unplaced = against(&[("new/page.md", Some("New."))], &[RESTART, PRICES]);
    assert_eq!(again(&unplaced), both);
    let unrecorded = against(&[], &[RESTART, PRICES, ("model", "another")]);
    assert_eq!(again(&unrecorded), both);
    let mut older = evidence();
    older.core = "0.0.0".to_owned();
    let version = older.against(&library(&[]), &now(&[RESTART, PRICES]), kits::bundled());
    assert_eq!(again(&version), both);
}

#[test]
fn a_stopped_check_or_one_that_does_not_say_what_it_ran_on_never_stands_for_a_change() {
    let mut stopped = evidence();
    stopped.results[0].passed = false;
    let standing = stopped.against(&library(&[]), &now(&[RESTART, PRICES]), kits::bundled());
    assert_eq!(again(&standing), ["restart"]);

    let silent = Evidence::of(
        vec![
            ran("silent", &[], &[], &[]),
            ran("gone", &["retired"], &["retired"], &[]),
        ],
        &library(&[]),
    );
    let same = silent.against(&library(&[]), &now(&[]), kits::bundled());
    assert_eq!(again(&same), ["gone"]);
    assert_eq!(same.stands, ["silent"]);
    let changed = library(&[("skills/sourcechk/SKILL.md", Some("Open two."))]);
    let after = silent.against(&changed, &now(&[]), kits::bundled());
    assert_eq!(again(&after), ["silent", "gone"]);
}

#[test]
fn an_unspecified_extra_skill_in_other_requires_a_recheck() {
    let results = vec![ran("lookup", &[], &["other"], &[])];
    let evidence = Evidence::of(results, &library(&[]));
    let changed = library(&[("skills/operations-health/SKILL.md", Some("Check."))]);
    let standing = evidence.against(&changed, &now(&[]), kits::bundled());
    assert_eq!(again(&standing), ["lookup"]);
}

#[test]
fn losing_execute_permission_invalidates_only_the_affected_result() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let skill = root.join("skills/sourcechk");
    fs::create_dir_all(skill.join("scripts")).unwrap();
    fs::write(skill.join("SKILL.md"), "Check a source.").unwrap();
    let script = skill.join("scripts/check.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    let read = |mode| {
        fs::set_permissions(&script, fs::Permissions::from_mode(mode)).unwrap();
        Library::read(&root).unwrap()
    };
    let results = vec![
        ran("source", &["sourcechk"], &[], &[]),
        ran("image", &[], &["image"], &[]),
    ];
    let evidence = Evidence::of(results, &read(0o755));
    let before = evidence.against(&read(0o700), &now(&[]), kits::bundled());
    let after = evidence.against(&read(0o644), &now(&[]), kits::bundled());
    fs::remove_dir_all(root).unwrap();
    assert_eq!(before.stands, ["source", "image"]);
    assert_eq!(again(&after), ["source"]);
    assert_eq!(after.stands, ["image"]);
}
