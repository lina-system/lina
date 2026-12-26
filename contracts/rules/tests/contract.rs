//! Reading a product's contract, through the files a product writes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use psyche_rules::{Contract, Duty, Feature, Refused};
use semver::Version;

/// A folder of its own for one test, removed with the value.
struct Folder(PathBuf);

impl Folder {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("contract-{}-{next}", std::process::id()));
        for (file, text) in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(root)
    }

    fn read(&self) -> Result<Contract, Refused> {
        Contract::read(&self.0, &running("0.1.0-alpha.2"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PRODUCT: &str = "format: unstable-1\nname: Harbor\nmade_for: 0.1.0-alpha.2\n";

fn running(version: &str) -> Version {
    version.parse().unwrap()
}

/// The files the refusal names, and its text.
fn refused(files: &[(&str, &str)]) -> (Vec<String>, String) {
    let refused = Folder::new(files).read().unwrap_err();
    let named = refused.0.iter().map(|fault| fault.file.clone()).collect();
    (named, refused.to_string())
}

#[test]
fn reads_every_part_of_the_example() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("example");
    let contract = Contract::read(&folder, &running("0.1.0-alpha.2")).unwrap();
    assert_eq!(contract.name, "Harbor");
    assert_eq!(contract.former_names, ["Old Quay"]);
    assert!(contract.features.contains(&Feature::World));
    let [mara, oskar] = &contract.agents[..] else {
        panic!("two agents: {:?}", contract.agents)
    };
    assert_eq!((mara.id.as_str(), oskar.id.as_str()), ("mara", "oskar"));
    assert_eq!(mara.domains[0].keywords, ["mooring", "tide"]);
    assert!(mara.domains[0].default && !oskar.domains[1].default);
    assert_eq!(contract.world.unwrap().places.len(), 3);
    assert!(contract.texts.every_agent.unwrap().contains("one town"));
    assert!(contract.texts.app_words.unwrap().ends_with("for the notes"));
    assert!(
        contract
            .methods
            .skills
            .unwrap()
            .join("tide-table/SKILL.md")
            .is_file()
    );
    assert_eq!(contract.methods.kits, None);
}

#[test]
fn a_product_file_alone_is_a_contract() {
    let contract = Folder::new(&[("product.yaml", PRODUCT)]).read().unwrap();
    assert!(contract.features.is_empty() && contract.agents.is_empty());
    assert_eq!((contract.world, contract.texts.every_agent), (None, None));
}

#[test]
fn no_contract_reaches_a_duty() {
    for duty in Duty::ALL {
        for product in [
            format!("{PRODUCT}{duty}: false\n"),
            format!("{PRODUCT}duties: {{{duty}: off}}\n"),
            format!("{PRODUCT}features: [{duty}]\n"),
        ] {
            let (files, text) = refused(&[("product.yaml", &product)]);
            assert_eq!(files, ["product.yaml"]);
            assert!(
                text.contains("no contract can change or switch one off"),
                "{text}"
            );
        }
        let agent = format!("name: Mara\n{duty}: false\n");
        let (files, _) = refused(&[("product.yaml", PRODUCT), ("agents/mara.yaml", &agent)]);
        assert_eq!(files, ["agents/mara.yaml"]);
    }
}

#[test]
fn one_refusal_names_every_wrong_file() {
    let (files, text) = refused(&[
        ("product.yaml", &format!("{PRODUCT}colour: blue\n")),
        ("world.yaml", "setting: ' '\n"),
        ("agents/Mara.yaml", "name: Mara\n"),
        ("agents/oskar.yaml", "name: Oskar\ncolor: blue\n"),
        ("texts/every-agent.md", ""),
        ("texts/app-words.md", "one\ntwo\n"),
        ("methods/spells/one.md", "x"),
        ("notes.txt", "x"),
    ]);
    assert_eq!(
        files,
        [
            "notes.txt",
            "product.yaml",
            "world.yaml",
            "agents/Mara.yaml",
            "agents/oskar.yaml",
            "texts/every-agent.md",
            "texts/app-words.md",
            "methods/spells/",
        ]
    );
    assert!(text.contains("unknown field `colour`"), "{text}");
}

#[test]
fn a_field_that_is_written_has_a_value() {
    let (files, text) = refused(&[
        (
            "product.yaml",
            &format!("{PRODUCT}former_names: [Quay, ]\nfeatures:\n"),
        ),
        (
            "world.yaml",
            "setting: A harbor.\nplaces:\n  - # the quay\n",
        ),
        ("agents/mara.yaml", "name: Mara\ncolor: #1a6b8c\n"),
        (
            "agents/oskar.yaml",
            "name: Oskar\ndomains:\n  - {area: berths, label: }\n",
        ),
    ]);
    assert_eq!(
        files,
        [
            "product.yaml",
            "world.yaml",
            "agents/mara.yaml",
            "agents/oskar.yaml"
        ]
    );
    for part in [
        "features has no value",
        "places has no value",
        "domains.label has no value",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let color =
        "color has no value: a # begins a comment, so write the color in quotes, as \"#1a2b3c\"";
    assert!(text.contains(color), "{text}");
}

#[test]
fn an_area_has_one_default_agent() {
    let agent = "name: A\ndomains:\n  - {area: Berths, label: Berths, default: true}\n";
    let other = agent.replace("Berths,", "berths,");
    let (files, text) = refused(&[
        ("product.yaml", PRODUCT),
        ("agents/mara.yaml", agent),
        ("agents/oskar.yaml", &other),
    ]);
    assert_eq!(files, ["agents/oskar.yaml"]);
    assert!(text.contains("mara is already the default agent"), "{text}");
}

#[test]
fn a_contract_fits_the_version_it_was_made_for_and_later_ones_of_the_same_minor() {
    let folder = Folder::new(&[("product.yaml", PRODUCT)]);
    for version in [
        "0.1.0-alpha.2",
        "0.1.0-alpha.2.dev.812+0a1b2c3d4e",
        "0.1.0",
        "0.1.7",
    ] {
        let read = Contract::read(&folder.0, &running(version));
        assert!(read.is_ok(), "{version}: {read:?}");
    }
    for (version, remedy) in [
        (
            "0.1.0-alpha.1",
            "raise the running version to 0.1.0-alpha.2",
        ),
        ("0.2.0", "raise made_for to a version of 0.2"),
        ("1.1.0", "raise made_for to a version of 1.1"),
    ] {
        let text = Contract::read(&folder.0, &running(version))
            .unwrap_err()
            .to_string();
        assert!(text.contains(remedy), "{version}: {text}");
    }
    let build = PRODUCT.replace("alpha.2", "alpha.2+zzz");
    let build = Folder::new(&[("product.yaml", &build)]).read();
    assert!(build.is_ok(), "a build of the same version: {build:?}");
    let named = format!("{PRODUCT}former_names: [Quay, ' ']\n");
    let (_, text) = refused(&[("product.yaml", &named)]);
    assert!(text.contains("former_names must not be empty"), "{text}");
    let other = PRODUCT.replace("unstable-1", "unstable-9");
    let (_, text) = refused(&[("product.yaml", &other)]);
    assert!(text.contains("this core reads \"unstable-1\""), "{text}");
}
