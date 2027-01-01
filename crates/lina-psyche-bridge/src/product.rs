// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::path::Path;

use psyche_system::contract::{Contract, Fault, Unreadable};

use crate::product_schemas;

/// The stable ID under which Psyche's storage keeps LINA's tables. It must never change, unlike
/// the name in `product.yaml`, which people and models read.
pub const PRODUCT_ID: &str = "lina";

/// The version of the linked Psyche crates. The version of LINA says nothing about the contract.
pub const PSYCHE_VERSION: &str = "0.0.1-alpha.1";

/// Reads `agents/product/` for the linked Psyche and adds LINA's [schemas](product_schemas).
///
/// The schemas have one source, so a folder that declares some of its own is refused.
pub fn read_product(folder: &Path) -> Result<Contract, Unreadable> {
    let running = PSYCHE_VERSION.parse().expect("a full version");
    let mut contract = Contract::read(folder, &running)?;
    if !contract.schemas.is_empty() {
        return Err(Unreadable(vec![Fault {
            file: "product.yaml".into(),
            problem: "schemas belong in crates/lina-psyche-bridge/src/migrations.rs".into(),
        }]));
    }
    contract.schemas = product_schemas();
    Ok(contract)
}

/// What the agent is told first: the text of every agent, then who this one is.
/// `{{shared}}` stands for rules of Psyche that belong to its own app.
#[cfg(unix)]
pub(crate) fn instructions(contract: &Contract) -> String {
    let every_agent = contract.texts.every_agent.as_deref().unwrap_or_default();
    let mut parts = vec![every_agent.replace("{{shared}}\n", "").trim().to_owned()];
    if let Some(agent) = contract.agents.iter().find(|agent| agent.id == PRODUCT_ID) {
        parts.push(format!("# Who you are\n\nYou are {}.", agent.name));
        if !agent.specialty.is_empty() {
            parts.push(format!("Your domain: {}", agent.specialty.trim()));
        }
        parts.push(agent.voice.trim().to_owned());
    }
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn lina_is_told_that_it_is_a_companion_and_who_it_is() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../agents/product");
        let contract = read_product(Path::new(folder)).unwrap();
        let told = instructions(&contract);

        let opening = told.split("\n## ").next().unwrap();
        assert!(opening.contains("companion"), "{opening}");
        assert!(!told.contains("{{"), "a placeholder is left");
        let lina = &contract.agents[0];
        for own in [&lina.name, &lina.specialty, &lina.voice] {
            assert!(!own.trim().is_empty());
            assert!(told.contains(own.trim()), "{own}");
        }
        // Prohibitions had crowded out everything else.
        let words = told.split(|c: char| !c.is_alphanumeric());
        let never = words.filter(|word| word.eq_ignore_ascii_case("never"));
        assert!(never.count() <= 5);
    }
}
