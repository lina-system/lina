// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::path::Path;

use psys_contract::{Contract, Fault, Unreadable};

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
