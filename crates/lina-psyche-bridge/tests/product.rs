// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's own product folder under the reader of the linked Psyche.

use std::fs;
use std::path::Path;

use lina_psyche_bridge::{Feature, PRODUCT_ID, PSYCHE_VERSION, product_schemas, read_product};

const PRODUCT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../agents/product");

/// The refusal of a folder that holds only this `product.yaml`.
fn refusal(product: &str) -> String {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("product.yaml"), product).unwrap();
    read_product(folder.path()).unwrap_err().to_string()
}

#[test]
fn psyche_takes_the_product_folder_of_lina_with_the_seven_schemas_and_without_world() {
    let contract = read_product(Path::new(PRODUCT)).unwrap();

    assert_eq!(PRODUCT_ID, "lina");
    assert_eq!(contract.agents.len(), 1);
    assert_eq!(contract.agents[0].id, "lina");
    assert_eq!(contract.made_for.to_string(), PSYCHE_VERSION);
    assert!(!contract.features.contains(&Feature::World));
    assert!(contract.schemas.keys().eq([
        "product_lina_capture",
        "product_lina_channels",
        "product_lina_goals",
        "product_lina_identity",
        "product_lina_permissions",
        "product_lina_talk",
        "product_lina_vault",
    ]));
    assert_eq!(contract.schemas, product_schemas());
}

#[test]
fn a_folder_made_for_another_psyche_is_refused() {
    // 0.0.1 is LINA's own version and later than the linked alpha.
    for made_for in ["0.0.1-alpha.2", "0.0.1", "0.1.0-alpha.2", "1.0.0"] {
        let error = refusal(&format!(
            "format: unstable-1\nname: LINA\nmade_for: {made_for}\n"
        ));
        assert!(
            error.contains(&format!("made_for is {made_for}")),
            "{error}"
        );
        assert!(error.contains(PSYCHE_VERSION), "{error}");
    }
}

#[test]
fn a_folder_with_schemas_of_its_own_is_refused() {
    let error = refusal(&format!(
        "format: unstable-1\nname: LINA\nmade_for: {PSYCHE_VERSION}\n\
         schemas:\n  product_lina_talk: [CREATE TABLE other (body text)]\n"
    ));
    assert!(error.contains("migrations.rs"), "{error}");
}

/// Cargo cannot tell a program the version of a dependency, so the constant is written by hand.
#[test]
fn the_version_given_to_psyche_is_that_of_the_linked_crates() {
    let lock = include_str!("../../Cargo.lock");
    let versions: Vec<_> = lock
        .split("[[package]]")
        .filter(|package| {
            package.contains("source = \"git+https://github.com/thisisjun786/psyche?")
        })
        .map(|package| package.lines().find(|line| line.starts_with("version = ")))
        .collect();
    let expected = format!("version = \"{PSYCHE_VERSION}\"");
    assert!(!versions.is_empty());
    assert!(versions.iter().all(|&version| version == Some(&*expected)));
}
