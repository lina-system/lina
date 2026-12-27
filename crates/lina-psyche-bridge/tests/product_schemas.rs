// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Replay each public migration history under Psyche's additive SQL rules.

use std::collections::BTreeMap;

use lina_psyche_bridge::product_schemas;

type Columns<'a> = BTreeMap<&'a str, &'a str>;

fn identifier(name: &str) -> bool {
    name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn add_field<'a>(columns: &mut Columns<'a>, field: &'a str, at: &str) {
    let mut words = field.split_ascii_whitespace();
    let (Some(name), Some(ty), None) = (words.next(), words.next(), words.next()) else {
        panic!("{at}: expected column name and type, got {field:?}");
    };
    assert!(identifier(name), "{at}: invalid column {name}");
    assert!(
        !matches!(name, "seat" | "source"),
        "{at}: host column {name}"
    );
    assert!(
        matches!(
            ty,
            "text" | "bigint" | "integer" | "boolean" | "jsonb" | "timestamptz" | "uuid" | "bytea"
        ),
        "{at}: unsupported type {ty}"
    );
    assert!(
        columns.insert(name, ty).is_none(),
        "{at}: duplicate column {name}"
    );
}

fn replay(schemas: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, Columns<'_>> {
    let mut result = BTreeMap::new();
    for (schema, history) in schemas {
        assert!(
            schema.len() <= 63 && schema.strip_prefix("product_").is_some_and(identifier),
            "invalid namespace {schema}"
        );
        assert!(!history.is_empty(), "{schema}: empty history");
        let mut tables = BTreeMap::new();
        for (index, script) in history.iter().enumerate() {
            let at = format!("{schema} v{}", index + 1);
            let sql = script.trim().trim_end_matches(';').trim_end();
            if let Some(create) = sql.strip_prefix("CREATE TABLE ") {
                let Some((table, fields)) =
                    create.strip_suffix(')').and_then(|s| s.split_once('('))
                else {
                    panic!("{at}: invalid CREATE TABLE {create:?}");
                };
                let table = table.trim();
                assert!(identifier(table), "{at}: invalid table {table}");
                let mut columns = Columns::new();
                for field in fields.split(',') {
                    add_field(&mut columns, field, &at);
                }
                assert!(
                    tables.insert(table, columns).is_none(),
                    "{at}: duplicate table {table}"
                );
            } else if let Some((table, field)) = sql
                .strip_prefix("ALTER TABLE ")
                .and_then(|s| s.split_once(" ADD COLUMN "))
            {
                let columns = tables
                    .get_mut(table)
                    .unwrap_or_else(|| panic!("{at}: table {table:?} was never created"));
                add_field(columns, field, &at);
            } else {
                panic!("{at}: unsupported migration {sql:?}");
            }
        }

        for (table, fields) in tables {
            result.insert(format!("{schema}.{table}"), fields);
        }
    }
    result
}

#[test]
fn origins_retain_revision_identity_separately_from_raw_expiry() {
    let schemas = product_schemas();
    let tables = replay(&schemas);
    let channels = &tables["product_lina_channels.originals"];
    assert_eq!(channels["holder_kind"], "text");
    for domain in ["channels", "capture"] {
        let original = &tables[&format!("product_lina_{domain}.originals")];
        for key in ["holder_id", "instance", "native_event_id", "revision"] {
            assert_eq!(original[key], "text");
        }
        assert_eq!(original["received_at"], "timestamptz");
    }
    let capture = &tables["product_lina_capture.originals"];
    assert_eq!(capture["raw_ref"], "text");
    assert_eq!(capture["raw_expired_at"], "timestamptz");
}

#[test]
fn linked_rows_keep_scoped_keys_and_vault_values_stay_external() {
    let schemas = product_schemas();
    let tables = replay(&schemas);
    let links = &tables["product_lina_identity.account_links"];
    assert_eq!(links["holder_id"], "text");
    assert_eq!(links["holder_kind"], "text");
    assert_eq!(links["account_ref"], "text");
    let messages = &tables["product_lina_talk.messages"];
    assert_eq!(messages["conversation_id"], "text");
    assert_eq!(messages["turn_index"], "bigint");
    for table in ["goals", "evidence"] {
        let columns = &tables[&format!("product_lina_goals.{table}")];
        assert_eq!(columns["goal_id"], "text");
        assert_eq!(columns["plan_version"], "bigint");
    }
    for table in ["approvals", "attempts"] {
        let columns = &tables[&format!("product_lina_permissions.{table}")];
        assert_eq!(columns["act_key"], "text");
        assert_eq!(columns["agent_id"], "text");
    }
    for table in ["credential_handles", "sign_in_grants"] {
        let columns = &tables[&format!("product_lina_vault.{table}")];
        assert_eq!(columns["holder_id"], "text");
        assert_eq!(columns["credential_id"], "text");
        for &name in columns.keys() {
            assert!(
                matches!(name, "holder_id" | "credential_id" | "site" | "state")
                    || (table == "sign_in_grants"
                        && matches!(name, "grant_id" | "agent_id" | "task_id")),
                "unexpected vault field {name}"
            );
        }
    }
    let grant = &tables["product_lina_vault.sign_in_grants"];
    for key in ["grant_id", "task_id", "agent_id", "site"] {
        assert_eq!(grant[key], "text");
    }
}
