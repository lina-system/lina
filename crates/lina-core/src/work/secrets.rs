//! The secrets of the install's one vault (docs/design/secrets.md). Callers say an item's title and a field's label;
//! only a backend turns them into a value, and the value is a [`Secret`], which cannot be printed, compared, copied
//! into JSON or logged.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use super::{SecretAction, SecretBy, SecretUse, secret_use};
use crate::store::{StoreError, Transaction};

mod op;

pub use op::Op;

/// The stand-in's vault, as the record names it.
#[cfg(any(test, feature = "test-tools"))]
const STAND_IN: &str = "stand-in";

/// A value of the vault. It has no `Debug`, `Display`, `Clone`, `PartialEq` or `Serialize`, so no log line, message,
/// row or model request can hold it by accident.
pub struct Secret(String);

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Secret(value)
    }
}

impl Secret {
    /// The value in base64, for the claim's answer. It is one of the two ways a value leaves the core; the other sets a
    /// command's environment.
    pub(crate) fn base64(&self) -> String {
        STANDARD.encode(&self.0)
    }
}

/// One item a task's run needs: the item's title, the field's label, and the variable the tool reads it from, which
/// with `file` holds the path of a file that holds the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub item: String,
    pub field: String,
    pub env: String,
    #[serde(default)]
    pub file: bool,
}

/// One value `use` read, with the backend's id of its item, which is no secret: the record names the item by it.
pub struct Used {
    pub item: String,
    pub value: Secret,
}

/// The vault and the token the core starts with: secrets are on only with both.
pub struct Account {
    pub vault: String,
    pub token: Secret,
}

/// One field of an item as a write gives it. A concealed field holds a password or a key, a plain one a user name or
/// an address.
pub struct Field {
    pub label: String,
    pub value: Secret,
    pub concealed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error(
        "Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN."
    )]
    Off,
    #[error("No item is titled \"{0}\" in this install's vault.")]
    Missing(String),
    #[error("\"{title}\" has no field \"{label}\"")]
    NoField { title: String, label: String },
    /// An `add` never replaces, and an archived item keeps its title.
    #[error("An item is already titled \"{0}\" in this install's vault.")]
    Taken(String),
    /// The backend tells items apart by id, and the core never chooses between two of one title.
    #[error("{count} items are titled \"{title}\"")]
    Doubled { count: usize, title: String },
    /// The backend did not start, did not end in time, or failed: its own line, masked.
    #[error("The secrets backend did not answer: {0}. Nothing was read.")]
    Away(String),
    /// A write was sent and no answer came; the core never sends it again.
    #[error(
        "The secrets backend did not answer. \"{0}\" may or may not have been changed. List the vault to see."
    )]
    Unanswered(String),
    /// A shorter value cannot be told apart from ordinary text in a result, so neither the mask nor the check finds it.
    #[error("The value of \"{0}\" is too short to be used")]
    Short(String),
}

/// The operations on the vault. Each names one item; none takes a list of titles, a pattern or "all", and only `use`
/// returns values.
pub trait Secrets: Sync {
    /// The titles of the vault's items, or with a title the field labels of that one item.
    fn list(
        &self,
        title: Option<&str>,
    ) -> impl Future<Output = Result<Vec<String>, SecretsError>> + Send;

    /// One value for each pair of title and field label, in their order.
    fn r#use(
        &self,
        pairs: &[(&str, &str)],
    ) -> impl Future<Output = Result<Vec<Used>, SecretsError>> + Send;

    /// Makes one item; returns its title.
    fn add(
        &self,
        title: &str,
        fields: Vec<Field>,
    ) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// Sets one field of the item, made when the item has none of that label; returns the title.
    fn change(
        &self,
        title: &str,
        field: Field,
    ) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// Moves the item to the backend's archive; returns the title.
    fn archive(&self, title: &str) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// Deletes the item; returns the title. Its caller asks the person first.
    fn delete(&self, title: &str) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// A link to the item that opens only for `addresses`, until `expires` from now. Its caller asks the person first.
    fn share(
        &self,
        title: &str,
        addresses: &[String],
        expires: Duration,
    ) -> impl Future<Output = Result<String, SecretsError>> + Send;
}

/// The backend the core's callers reach the vault through. A caller never sees an item's id or the vault's name: the
/// record does.
#[derive(Clone)]
pub enum Vault {
    /// Every operation answers [`SecretsError::Off`].
    Off,
    Op(Arc<Op>),
    #[cfg(any(test, feature = "test-tools"))]
    StandIn(Arc<StandIn>),
}

impl Vault {
    /// The titles of the vault's items, or with a title the field labels of that one item.
    pub async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
        match self {
            Vault::Off => Err(SecretsError::Off),
            Vault::Op(op) => op.list(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn(stand_in) => stand_in.list(title).await,
        }
    }

    /// One value for each pair of title and field label, in their order, which only [`Read::record`] hands over. It
    /// takes no transaction, so a slow backend holds no lock of the store.
    pub async fn read(&self, pairs: &[(&str, &str)]) -> Result<Read, SecretsError> {
        match self {
            Vault::Off => Err(SecretsError::Off),
            Vault::Op(op) => ask(op.as_ref(), &op.vault, pairs).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn(stand_in) => ask(stand_in.as_ref(), STAND_IN, pairs).await,
        }
    }
}

/// Reads every pair from `backend` and refuses a value shorter than 8 characters.
async fn ask(
    backend: &impl Secrets,
    vault: &str,
    pairs: &[(&str, &str)],
) -> Result<Read, SecretsError> {
    let used = backend.r#use(pairs).await?;
    let short = pairs
        .iter()
        .zip(&used)
        .find(|(_, used)| used.value.0.chars().count() < 8);
    if let Some(((title, _), _)) = short {
        return Err(SecretsError::Short((*title).to_owned()));
    }
    let pairs = pairs
        .iter()
        .map(|&(title, field)| (title.to_owned(), field.to_owned()))
        .collect();
    Ok(Read {
        vault: vault.to_owned(),
        pairs,
        used,
    })
}

/// What [`Vault::read`] read. Its values leave it only with their rows of the record, and a read that is dropped writes
/// none.
pub struct Read {
    vault: String,
    pairs: Vec<(String, String)>,
    used: Vec<Used>,
}

impl Read {
    /// Writes one row for each pair in `transaction`, then returns the values in the pairs' order.
    pub async fn record(
        self,
        transaction: &Transaction<'_>,
        by: SecretBy<'_>,
    ) -> Result<Vec<Secret>, StoreError> {
        for ((title, field), used) in self.pairs.iter().zip(&self.used) {
            let row = SecretUse {
                action: SecretAction::Use(field),
                title,
                item: &used.item,
                vault: &self.vault,
                by,
            };
            secret_use(transaction, row).await?;
        }
        Ok(self.used.into_iter().map(|used| used.value).collect())
    }
}

#[cfg(any(test, feature = "test-tools"))]
pub use stand_in::StandIn;

#[cfg(any(test, feature = "test-tools"))]
mod stand_in {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::Duration;

    use uuid::Uuid;

    use super::{Field, Secret, Secrets, SecretsError, Used};

    struct Item {
        id: String,
        fields: Vec<Field>,
        archived: bool,
    }

    /// The backend of tests: the vault's items in memory, by title. No test touches a real vault or token.
    #[derive(Default)]
    pub struct StandIn {
        items: Mutex<BTreeMap<String, Item>>,
        /// The line `list` and `use` answer while the backend is away.
        away: Mutex<Option<String>>,
        /// Every `use` takes it first, so a test that holds it holds the read open.
        open: tokio::sync::Mutex<()>,
    }

    impl StandIn {
        /// Sets the backend away with the line it answers, or with None back.
        pub fn away(&self, line: Option<&str>) {
            *self.away.lock().unwrap() = line.map(str::to_owned);
        }

        /// Holds every `use` until the guard is dropped.
        pub async fn hold(&self) -> tokio::sync::MutexGuard<'_, ()> {
            self.open.lock().await
        }

        fn answers(&self) -> Result<(), SecretsError> {
            match &*self.away.lock().unwrap() {
                Some(line) => Err(SecretsError::Away(line.clone())),
                None => Ok(()),
            }
        }

        /// Runs `then` on the live item titled `title`.
        fn with<T>(
            &self,
            title: &str,
            then: impl FnOnce(&mut Item) -> Result<T, SecretsError>,
        ) -> Result<T, SecretsError> {
            let mut items = self.items.lock().unwrap();
            match items.get_mut(title) {
                Some(item) if !item.archived => then(item),
                _ => Err(SecretsError::Missing(title.to_owned())),
            }
        }
    }

    impl Secrets for StandIn {
        async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
            self.answers()?;
            match title {
                Some(title) => self.with(title, |item| {
                    Ok(item
                        .fields
                        .iter()
                        .map(|field| field.label.clone())
                        .collect())
                }),
                None => {
                    let items = self.items.lock().unwrap();
                    let live = items.iter().filter(|(_, item)| !item.archived);
                    Ok(live.map(|(title, _)| title.clone()).collect())
                }
            }
        }

        async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Used>, SecretsError> {
            drop(self.open.lock().await);
            self.answers()?;
            pairs
                .iter()
                .map(|&(title, label)| {
                    self.with(title, |item| {
                        let field = item.fields.iter().find(|field| field.label == label);
                        let field = field.ok_or_else(|| SecretsError::NoField {
                            title: title.to_owned(),
                            label: label.to_owned(),
                        })?;
                        Ok(Used {
                            item: item.id.clone(),
                            value: Secret(field.value.0.clone()),
                        })
                    })
                })
                .collect()
        }

        async fn add(&self, title: &str, fields: Vec<Field>) -> Result<String, SecretsError> {
            let mut items = self.items.lock().unwrap();
            if items.contains_key(title) {
                return Err(SecretsError::Taken(title.to_owned()));
            }
            let item = Item {
                id: Uuid::new_v4().to_string(),
                fields,
                archived: false,
            };
            items.insert(title.to_owned(), item);
            Ok(title.to_owned())
        }

        async fn change(&self, title: &str, field: Field) -> Result<String, SecretsError> {
            self.with(title, |item| {
                item.fields.retain(|kept| kept.label != field.label);
                item.fields.push(field);
                Ok(title.to_owned())
            })
        }

        async fn archive(&self, title: &str) -> Result<String, SecretsError> {
            self.with(title, |item| {
                item.archived = true;
                Ok(title.to_owned())
            })
        }

        async fn delete(&self, title: &str) -> Result<String, SecretsError> {
            self.with(title, |_| Ok(()))?;
            self.items.lock().unwrap().remove(title);
            Ok(title.to_owned())
        }

        async fn share(
            &self,
            title: &str,
            _addresses: &[String],
            _expires: Duration,
        ) -> Result<String, SecretsError> {
            self.with(title, |_| Ok(format!("https://share.invalid/{title}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Field, Secret, Secrets, SecretsError, StandIn, Used};

    fn field(label: &str, value: &str, concealed: bool) -> Field {
        Field {
            label: label.to_owned(),
            value: Secret(value.to_owned()),
            concealed,
        }
    }

    fn values(used: Vec<Used>) -> Vec<String> {
        used.into_iter().map(|used| used.value.0).collect()
    }

    #[tokio::test]
    async fn the_stand_in_keeps_one_item_per_title_and_hands_values_only_to_use() {
        let vault = StandIn::default();
        let fields = vec![
            field("username", "person@example.com", false),
            field("password", "first-password-value", true),
        ];
        assert_eq!(vault.add("mail", fields).await.unwrap(), "mail");
        assert!(matches!(
            vault.add("mail", Vec::new()).await,
            Err(SecretsError::Taken(title)) if title == "mail"
        ));
        assert_eq!(vault.list(None).await.unwrap(), ["mail"]);
        assert_eq!(
            vault.list(Some("mail")).await.unwrap(),
            ["username", "password"]
        );

        let changed = field("password", "second-password-value", true);
        assert_eq!(vault.change("mail", changed).await.unwrap(), "mail");
        let used = vault.r#use(&[("mail", "password"), ("mail", "username")]);
        assert_eq!(
            values(used.await.unwrap()),
            ["second-password-value", "person@example.com"]
        );
        assert!(matches!(
            vault.r#use(&[("mail", "token")]).await,
            Err(SecretsError::NoField { title, label }) if title == "mail" && label == "token"
        ));

        let friend = ["friend@example.com".to_owned()];
        let link = vault
            .share("mail", &friend, Duration::from_secs(3600))
            .await;
        assert!(link.unwrap().contains("mail"));
        assert_eq!(vault.archive("mail").await.unwrap(), "mail");
        assert!(vault.list(None).await.unwrap().is_empty());
        assert!(matches!(
            vault.r#use(&[("mail", "password")]).await,
            Err(SecretsError::Missing(title)) if title == "mail"
        ));
        assert!(matches!(
            vault.add("mail", Vec::new()).await,
            Err(SecretsError::Taken(_))
        ));
        assert!(matches!(
            vault.delete("mail").await,
            Err(SecretsError::Missing(_))
        ));
    }

    #[tokio::test]
    async fn a_delete_leaves_no_item_behind() {
        let vault = StandIn::default();
        vault
            .add(
                "key",
                vec![field("credential", "a-key-of-some-length", true)],
            )
            .await
            .unwrap();
        assert_eq!(vault.delete("key").await.unwrap(), "key");
        assert!(vault.list(None).await.unwrap().is_empty());
        assert!(vault.add("key", Vec::new()).await.is_ok());
    }
}
