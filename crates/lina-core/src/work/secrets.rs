//! The secrets of the install's one vault (docs/design/secrets.md). Callers say an item's title and a field's label;
//! only a backend turns them into a value, and the value is a [`Secret`], which cannot be printed, compared, copied
//! into JSON or logged.

use std::time::Duration;

mod op;

pub use op::Op;

/// A value of the vault. It has no `Debug`, `Display`, `Clone`, `PartialEq` or `Serialize`, so no log line, message,
/// row or model request can hold it by accident.
pub struct Secret(String);

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Secret(value)
    }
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
}

/// The operations on the vault. Each names one item; none takes a list of titles, a pattern or "all", and only `use`
/// returns values. A write returns the backend's id of the item, which the record needs and only the backend knows.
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
    ) -> impl Future<Output = Result<Vec<Secret>, SecretsError>> + Send;

    /// Makes one item; returns its id.
    fn add(
        &self,
        title: &str,
        fields: Vec<Field>,
    ) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// Sets one field of the item, made when the item has none of that label; returns the item's id.
    fn change(
        &self,
        title: &str,
        field: Field,
    ) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// Moves the item to the backend's archive; returns its id.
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

/// The install's vault as a turn reaches it: its name and the backend that holds it.
pub struct Vault {
    pub name: String,
    pub backend: Backend,
}

impl Vault {
    /// The vault of an account: the `op` backend, or in a test build the stand-in, so no test reaches a real vault.
    pub fn of(account: Account) -> Self {
        let name = account.vault.clone();
        #[cfg(not(any(test, feature = "test-tools")))]
        let backend = Backend::Op(Op::new(
            account,
            std::env::var_os("PATH").unwrap_or_default(),
            std::env::var_os("HOME").unwrap_or_default(),
        ));
        #[cfg(any(test, feature = "test-tools"))]
        let backend = Backend::StandIn(StandIn::default());
        Vault { name, backend }
    }
}

/// The backend of a vault.
pub enum Backend {
    Op(Op),
    #[cfg(any(test, feature = "test-tools"))]
    StandIn(StandIn),
}

impl Secrets for Backend {
    async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.list(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.list(title).await,
        }
    }

    async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Secret>, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.r#use(pairs).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.r#use(pairs).await,
        }
    }

    async fn add(&self, title: &str, fields: Vec<Field>) -> Result<String, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.add(title, fields).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.add(title, fields).await,
        }
    }

    async fn change(&self, title: &str, field: Field) -> Result<String, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.change(title, field).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.change(title, field).await,
        }
    }

    async fn archive(&self, title: &str) -> Result<String, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.archive(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.archive(title).await,
        }
    }

    async fn delete(&self, title: &str) -> Result<String, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.delete(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.delete(title).await,
        }
    }

    async fn share(
        &self,
        title: &str,
        addresses: &[String],
        expires: Duration,
    ) -> Result<String, SecretsError> {
        match *self {
            Backend::Op(ref op) => op.share(title, addresses, expires).await,
            #[cfg(any(test, feature = "test-tools"))]
            Backend::StandIn(ref stand_in) => stand_in.share(title, addresses, expires).await,
        }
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

    use super::{Field, Secret, Secrets, SecretsError};

    struct Item {
        id: String,
        fields: Vec<Field>,
        archived: bool,
    }

    /// The backend of tests: the vault's items in memory, by title. No test touches a real vault or token.
    #[derive(Default)]
    pub struct StandIn {
        items: Mutex<BTreeMap<String, Item>>,
    }

    impl StandIn {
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

        async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Secret>, SecretsError> {
            pairs
                .iter()
                .map(|&(title, label)| {
                    self.with(title, |item| {
                        let field = item.fields.iter().find(|field| field.label == label);
                        let field = field.ok_or_else(|| SecretsError::NoField {
                            title: title.to_owned(),
                            label: label.to_owned(),
                        })?;
                        Ok(Secret(field.value.0.clone()))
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
                id: Uuid::new_v4().simple().to_string(),
                fields,
                archived: false,
            };
            let id = item.id.clone();
            items.insert(title.to_owned(), item);
            Ok(id)
        }

        async fn change(&self, title: &str, field: Field) -> Result<String, SecretsError> {
            self.with(title, |item| {
                item.fields.retain(|kept| kept.label != field.label);
                item.fields.push(field);
                Ok(item.id.clone())
            })
        }

        async fn archive(&self, title: &str) -> Result<String, SecretsError> {
            self.with(title, |item| {
                item.archived = true;
                Ok(item.id.clone())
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

    use super::{Field, Secret, Secrets, SecretsError, StandIn};

    fn field(label: &str, value: &str, concealed: bool) -> Field {
        Field {
            label: label.to_owned(),
            value: Secret(value.to_owned()),
            concealed,
        }
    }

    fn values(secrets: Vec<Secret>) -> Vec<String> {
        secrets.into_iter().map(|secret| secret.0).collect()
    }

    #[tokio::test]
    async fn the_stand_in_keeps_one_item_per_title_and_hands_values_only_to_use() {
        let vault = StandIn::default();
        let fields = vec![
            field("username", "person@example.com", false),
            field("password", "first-password-value", true),
        ];
        let id = vault.add("mail", fields).await.unwrap();
        assert!(!id.is_empty());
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
        assert_eq!(vault.change("mail", changed).await.unwrap(), id);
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
        assert_eq!(vault.archive("mail").await.unwrap(), id);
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
