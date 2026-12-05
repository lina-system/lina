//! The vault items a command uses (docs/design/secrets.md, "A conversation"): each field is set as a variable on that
//! one command's shell, a row of the record is written before, and the shell's saved state keeps neither the names
//! nor the values.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

use serde::Deserialize;
use serde_json::Value;

use super::Call;
use crate::store::StoreError;
use crate::work::secrets::{Secret, Secrets, SecretsError};
use crate::work::{self, SecretAction, SecretBy, SecretUse};

/// One entry of the call's `secrets`: the item's field to set as the variable `env`.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Declared {
    item: String,
    field: String,
    pub(super) env: String,
}

/// The call's `secrets`, none when it has none. An entry of another shape, or a name a shell cannot export, is the
/// tool's error.
pub(super) fn declared(args: &Value) -> Result<Vec<Declared>, String> {
    let declared: Vec<Declared> = match args.get("secrets") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(secrets) => Vec::deserialize(secrets).map_err(|error| {
            format!("terminal's secrets are a list of item, field and env: {error}")
        })?,
    };
    let exportable = |name: &str| {
        name.starts_with(|first: char| !first.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    match declared.iter().find(|entry| !exportable(&entry.env)) {
        Some(entry) => Err(format!(
            "terminal's env \"{}\" is not a variable name: capital letters, digits and _, not starting with a digit.",
            entry.env
        )),
        None => Ok(declared),
    }
}

/// Reads each entry's value and records each use, in one transaction, before any value is handed on: the variables
/// to set, by name. An error is the tool's error and the command does not run.
pub(super) async fn read(
    call: &Call,
    declared: &[Declared],
) -> Result<Vec<(String, Secret)>, String> {
    let vault = call
        .vault
        .as_deref()
        .ok_or_else(|| SecretsError::Off.to_string())?;
    let pairs: Vec<(&str, &str)> = declared
        .iter()
        .map(|entry| (entry.item.as_str(), entry.field.as_str()))
        .collect();
    let titles: Vec<&str> = declared.iter().map(|entry| entry.item.as_str()).collect();
    let recording = |error: StoreError| {
        format!("terminal could not record its use of the secrets: {error}")
    };
    let used = match vault.r#use(&pairs).await {
        Ok(used) => used,
        Err(error) => {
            call.store
                .scoped(&call.agent, async |transaction| {
                    work::connection_read(transaction, vault.name(), &titles, Err(&error)).await
                })
                .await
                .map_err(recording)?;
            return Err(error.to_string());
        }
    };
    call.store
        .scoped(&call.agent, async |transaction| {
            for (entry, used) in declared.iter().zip(&used) {
                let row = SecretUse {
                    action: SecretAction::Use(&entry.field),
                    title: &entry.item,
                    item: &used.item,
                    vault: vault.name(),
                    by: SecretBy::Call {
                        conversation: call.conversation,
                        call: &call.id,
                    },
                };
                work::secret_use(transaction, row).await?;
            }
            work::connection_read(transaction, vault.name(), &titles, Ok(())).await
        })
        .await
        .map_err(recording)?;
    let named = declared.iter().zip(used);
    Ok(named
        .map(|(entry, used)| (entry.env.clone(), used.value))
        .collect())
}

/// Drops from the shell's saved variables each declared name, and each one whose value holds a value, so the next
/// command starts without them.
pub(super) fn forget(env: &mut Vec<(OsString, OsString)>, set: &[(String, Secret)]) {
    env.retain(|(name, value)| {
        let value = value.as_bytes();
        !set.iter().any(|(declared, secret)| {
            let secret = secret.open().as_bytes();
            name == declared.as_str() || value.windows(secret.len()).any(|window| window == secret)
        })
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Declared, declared};

    fn entry(env: &str) -> Declared {
        Declared {
            item: "service".to_owned(),
            field: "credential".to_owned(),
            env: env.to_owned(),
        }
    }

    #[test]
    fn a_call_without_secrets_declares_none() {
        for args in [
            json!({"command": "true"}),
            json!({"secrets": null}),
            json!({"secrets": []}),
        ] {
            assert_eq!(declared(&args).unwrap(), [], "{args}");
        }
    }

    #[test]
    fn an_entry_names_an_exportable_variable() {
        for env in ["SERVICE_TOKEN", "_TOKEN", "TOKEN_2", "A"] {
            let args = json!({"secrets": [{"item": "service", "field": "credential", "env": env}]});
            assert_eq!(declared(&args).unwrap(), [entry(env)], "{env}");
        }
        for env in [
            "",
            "2_TOKEN",
            "service_token",
            "SERVICE-TOKEN",
            "TOKEN NAME",
            "TÖKEN",
        ] {
            let args = json!({"secrets": [{"item": "service", "field": "credential", "env": env}]});
            let error = declared(&args).unwrap_err();
            assert!(error.contains("is not a variable name"), "{env}: {error}");
        }
    }

    #[test]
    fn an_entry_of_another_shape_is_refused() {
        for entries in [
            json!([{"item": "service", "field": "credential", "env": "TOKEN", "file": "key.pem"}]),
            json!([{"item": "service", "env": "TOKEN"}]),
            json!([{"item": "service", "field": 1, "env": "TOKEN"}]),
            json!({"item": "service", "field": "credential", "env": "TOKEN"}),
            json!("SERVICE_TOKEN"),
        ] {
            let error = declared(&json!({"secrets": entries})).unwrap_err();
            assert!(
                error.starts_with("terminal's secrets"),
                "{entries}: {error}"
            );
        }
    }
}
