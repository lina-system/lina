// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Offline assembly only. Psyche owns migration execution and the live registry.

use lina_psyche_bridge::{LinaDomain, ProductSchemaRegistry, product_schemas};
use std::collections::BTreeMap;

#[derive(Default)]
struct OfflineRegistry {
    schemas: BTreeMap<String, Vec<String>>,
}

impl ProductSchemaRegistry for OfflineRegistry {
    type Extension = BTreeMap<String, Vec<String>>;
    type Error = &'static str;

    fn register(&mut self, schemas: Self::Extension) -> Result<(), Self::Error> {
        if schemas.len() != 7 {
            return Err("expected seven LINA product schemas");
        }
        for domain in LinaDomain::ALL {
            let history = schemas
                .get(&domain.product_namespace())
                .ok_or("missing LINA schema")?;
            if history.is_empty() || history.iter().any(|sql| sql.trim().is_empty()) {
                return Err("empty LINA migration history");
            }
        }
        self.schemas = schemas;
        Ok(())
    }
}

fn main() -> Result<(), &'static str> {
    if !std::env::args_os().skip(1).eq(["--self-check"]) {
        return Err(
            "lina-core is not connected yet. Psyche is required to serve requests. Use --self-check for offline diagnostics.",
        );
    }
    let mut registry = OfflineRegistry::default();
    registry.register(product_schemas())?;
    lina_api::LinaCoreService::default().check_assembly()?;
    println!(
        "lina-core offline self-check passed ({} schemas registered in memory, app API assembled)",
        registry.schemas.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_namespace_or_empty_history_leaves_the_registry_empty() {
        let mut registry = OfflineRegistry::default();
        for key in ["unrelated".to_owned(), LinaDomain::Talk.product_namespace()] {
            let mut schemas = product_schemas();
            schemas.remove(&LinaDomain::Talk.product_namespace());
            schemas.insert(key, vec![]);
            assert!(registry.register(schemas).is_err());
            assert!(registry.schemas.is_empty());
        }
    }
}
