// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The core slot against an in-memory host.

use std::{fs, io, path::Path};

use lina_psyche_bridge::{
    ConnectError, CoreSlot, LinaDomain, ProductDefinitionLoader, ProductFolder,
    ProductSchemaRegistration, ProductSchemaRegistry, ProductSchemas, SchemaHooks, SlotState,
};

const SCHEMAS: [&str; 7] = [
    "lina_identity",
    "lina_talk",
    "lina_goals",
    "lina_channels",
    "lina_capture",
    "lina_permissions",
    "lina_vault",
];

/// Rows of one schema, each named after the source it came from.
struct Rows(Vec<String>);

impl SchemaHooks for Rows {
    type Backup = Vec<String>;
    type Withdrawal = str;
    type Error = &'static str;

    fn back_up(&self) -> Result<Vec<String>, &'static str> {
        Ok(self.0.clone())
    }

    fn restore(&mut self, backup: Vec<String>) -> Result<(), &'static str> {
        if !self.0.is_empty() {
            return Err("schema is not empty");
        }
        self.0 = backup;
        Ok(())
    }

    fn withdraw(&mut self, source: &str) -> Result<(), &'static str> {
        self.0.retain(|row| row != source);
        Ok(())
    }
}

#[derive(Default)]
struct Host {
    registered: Vec<ProductSchemaRegistration<Rows>>,
    refuse: Option<LinaDomain>,
}

impl Host {
    fn schema_names(&self) -> Vec<&'static str> {
        self.registered.iter().map(|r| r.schema_name()).collect()
    }

    fn rows(&self) -> Vec<Vec<String>> {
        self.registered
            .iter()
            .map(|r| r.hooks().back_up().unwrap())
            .collect()
    }
}

impl ProductSchemaRegistry for Host {
    type Extension = ProductSchemas<Rows>;
    type Error = (LinaDomain, &'static str);

    fn register(&mut self, extension: Self::Extension) -> Result<(), Self::Error> {
        let registrations = extension.into_registrations();
        for schema in &registrations {
            if self.refuse == Some(schema.domain()) {
                return Err((schema.domain(), "refused"));
            }
        }
        self.registered.extend(registrations);
        Ok(())
    }
}

/// Reads the product name from the real folder.
struct ProductName;

impl ProductDefinitionLoader for ProductName {
    type Definition = String;
    type Error = io::Error;

    fn load(&mut self, folder: &ProductFolder) -> Result<String, io::Error> {
        let text = fs::read_to_string(folder.as_path().join("product.yaml"))?;
        text.lines()
            .find_map(|line| line.strip_prefix("name: "))
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("product.yaml has no name"))
    }
}

fn checkout() -> ProductFolder {
    ProductFolder::under(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")))
}

fn schemas() -> ProductSchemas<Rows> {
    ProductSchemas::new(|domain| Rows(vec!["kept".into(), domain.schema_name().into()]))
}

#[test]
fn connects_with_the_product_definition_and_exactly_the_seven_lina_schemas() {
    let mut host = Host::default();
    let mut slot = CoreSlot::default();
    assert!(matches!(slot.state(), SlotState::Disconnected));

    let state = slot.connect(&checkout(), &mut ProductName, &mut host, schemas());

    assert!(matches!(state, SlotState::Connected(name) if name == "LINA"));
    assert_eq!(host.schema_names(), SCHEMAS);
}

#[test]
fn a_refusal_of_any_schema_leaves_the_slot_failed_and_names_the_domain() {
    for refused in LinaDomain::ALL {
        let mut host = Host {
            refuse: Some(refused),
            ..Host::default()
        };
        let mut slot = CoreSlot::default();
        let _ = slot.connect(&checkout(), &mut ProductName, &mut host, schemas());

        assert!(matches!(
            slot.state(),
            SlotState::Failed(ConnectError::Schema { domain, error: "refused" }) if *domain == refused
        ));
        assert!(host.registered.is_empty());

        // A second attempt must not hide the failure or register anything.
        host.refuse = None;
        let again = slot.connect(&checkout(), &mut ProductName, &mut host, schemas());
        assert!(matches!(again, SlotState::Failed(_)));
        assert!(host.registered.is_empty());
    }
}

#[test]
fn an_unreadable_product_definition_fails_before_any_schema_is_registered() {
    let mut host = Host::default();
    let mut slot = CoreSlot::default();
    let missing = ProductFolder::under(Path::new("/nonexistent"));

    let state = slot.connect(&missing, &mut ProductName, &mut host, schemas());

    let SlotState::Failed(error @ ConnectError::ProductDefinition(cause)) = state else {
        panic!("the slot must report the failed definition");
    };
    assert_eq!(cause.kind(), io::ErrorKind::NotFound);
    assert!(error.to_string().contains(&cause.to_string()));
    assert!(host.registered.is_empty());
}

#[test]
fn the_host_backs_up_withdraws_and_restores_one_schema_without_touching_the_others() {
    let mut host = Host::default();
    let mut slot = CoreSlot::default();
    let _ = slot.connect(&checkout(), &mut ProductName, &mut host, schemas());
    let before = host.rows();

    let talk = host.registered[1].hooks_mut();
    talk.withdraw("lina_talk").unwrap();
    talk.withdraw("lina_talk").unwrap();
    let mut expected = before.clone();
    expected[1] = vec!["kept".to_owned()];
    assert_eq!(host.rows(), expected);

    assert_eq!(
        host.registered[1].hooks_mut().restore(before[1].clone()),
        Err("schema is not empty")
    );
    host.registered[1].hooks_mut().withdraw("kept").unwrap();
    host.registered[1]
        .hooks_mut()
        .restore(before[1].clone())
        .unwrap();
    assert_eq!(host.rows(), before);
}
