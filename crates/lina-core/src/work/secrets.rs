//! The secrets of the install's one vault (docs/design/secrets.md). Callers say an item's title and a field's label;
//! only a backend turns them into a value, and the value is a [`Secret`], which cannot be printed, compared, copied
//! into JSON or logged.

use std::time::Duration;

use serde::{Deserialize, Serialize};

mod op;

pub use op::Op;

/// A value of the vault. It has no `Debug`, `Display`, `Clone`, `PartialEq` or `Serialize`, so no log line, message,
/// row or model request can hold it by accident.
pub struct Secret(String);

impl Secret {
    /// The value, opened for a command's environment, with the mask of its output and of its saved state, and for a
    /// run's claim answer, and by nothing else.
    pub(crate) fn open(&self) -> &str {
        &self.0
    }
}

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

/// One value as `use` hands it, with the backend's id of its item, which is no secret and which the record of uses
/// stores.
pub struct Used {
    pub item: String,
    pub value: Secret,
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
    #[error("The value of \"{0}\" is too short to be used")]
    TooShort(String),
    /// The backend tells items apart by id, and the core never chooses between two of one title.
    #[error("{count} items are titled \"{title}\"")]
    Doubled { count: usize, title: String },
    /// The backend did not start, did not end in time, or failed: its own line, masked.
    #[error("The secrets backend did not answer: {0}. Nothing was read.")]
    Away(String),
    /// A write that sent an item failed. The backend's own output is not in it: it may repeat the value in a spelling
    /// no mask knows.
    #[error("The write to \"{title}\" failed: {why}.")]
    NotWritten { title: String, why: String },
    /// A write was sent and no answer came; the core never sends it again.
    #[error(
        "The secrets backend did not answer. \"{0}\" may or may not have been changed. List the vault to see."
    )]
    Unanswered(String),
}

impl SecretsError {
    /// The title of the one item a failed read names, none for an error of the whole read.
    pub(crate) fn names_item(&self) -> Option<&str> {
        match self {
            SecretsError::Missing(title)
            | SecretsError::TooShort(title)
            | SecretsError::NoField { title, .. }
            | SecretsError::Doubled { title, .. } => Some(title),
            SecretsError::Off
            | SecretsError::Taken(_)
            | SecretsError::Away(_)
            | SecretsError::NotWritten { .. }
            | SecretsError::Unanswered(_) => None,
        }
    }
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
    ) -> impl Future<Output = Result<Vec<Used>, SecretsError>> + Send;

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

    /// Deletes the item; returns its id. Its caller asks the person first.
    fn delete(&self, title: &str) -> impl Future<Output = Result<String, SecretsError>> + Send;

    /// A link to a copy of the item that opens only for `addresses`, until `expires` from now, and with `once` for one
    /// view; returns the item's id and the link. Its caller asks the person first.
    fn share(
        &self,
        title: &str,
        addresses: &[String],
        expires: Duration,
        once: bool,
    ) -> impl Future<Output = Result<(String, String), SecretsError>> + Send;
}

/// What the core's secrets operations run on.
pub enum Vault {
    /// The vault `--secrets` names, read with the account's token.
    Op(Op),
    #[cfg(any(test, feature = "test-tools"))]
    StandIn { name: String, items: StandIn },
}

impl Vault {
    /// The vault's name, which the record of uses stores.
    pub fn name(&self) -> &str {
        match self {
            Vault::Op(op) => op.vault(),
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { name, .. } => name,
        }
    }
}

/// The fewest characters of a value that is kept out of results: a shorter one cannot be told apart from ordinary text
/// there. A vault item's value and a secret answer on a card share it.
pub const SHORTEST: usize = 8;

impl Secrets for Vault {
    async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
        match self {
            Vault::Op(op) => op.list(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.list(title).await,
        }
    }

    /// Refuses a value shorter than 8 characters, which cannot be told apart from ordinary text in a result, so the
    /// claim and `terminal` share the one refusal whatever the backend.
    async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Used>, SecretsError> {
        let used: Vec<Used> = match self {
            Vault::Op(op) => op.r#use(pairs).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.r#use(pairs).await,
        }?;
        let short = pairs
            .iter()
            .zip(&used)
            .find(|(_, used)| used.value.0.chars().count() < SHORTEST);
        match short {
            Some(((title, _), _)) => Err(SecretsError::TooShort((*title).to_owned())),
            None => Ok(used),
        }
    }

    async fn add(&self, title: &str, fields: Vec<Field>) -> Result<String, SecretsError> {
        match self {
            Vault::Op(op) => op.add(title, fields).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.add(title, fields).await,
        }
    }

    async fn change(&self, title: &str, field: Field) -> Result<String, SecretsError> {
        match self {
            Vault::Op(op) => op.change(title, field).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.change(title, field).await,
        }
    }

    async fn archive(&self, title: &str) -> Result<String, SecretsError> {
        match self {
            Vault::Op(op) => op.archive(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.archive(title).await,
        }
    }

    async fn delete(&self, title: &str) -> Result<String, SecretsError> {
        match self {
            Vault::Op(op) => op.delete(title).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.delete(title).await,
        }
    }

    async fn share(
        &self,
        title: &str,
        addresses: &[String],
        expires: Duration,
        once: bool,
    ) -> Result<(String, String), SecretsError> {
        match self {
            Vault::Op(op) => op.share(title, addresses, expires, once).await,
            #[cfg(any(test, feature = "test-tools"))]
            Vault::StandIn { items, .. } => items.share(title, addresses, expires, once).await,
        }
    }
}

#[cfg(any(test, feature = "test-tools"))]
pub use stand_in::StandIn;

#[cfg(any(test, feature = "test-tools"))]
mod stand_in {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use std::{fs, io};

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
        adds: AtomicUsize,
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

        /// The items of a JSON file `{"<title>": {"<label>": "<value>"}}`, every field concealed, so a test can start
        /// the real binary with known items. The labels of an item come in the order of their names.
        pub fn read(path: &Path) -> io::Result<StandIn> {
            let titles: BTreeMap<String, BTreeMap<String, String>> =
                serde_json::from_slice(&fs::read(path)?)?;
            let stand_in = StandIn::default();
            for (title, fields) in titles {
                let fields = fields.into_iter().map(|(label, value)| Field {
                    label,
                    value: Secret(value),
                    concealed: true,
                });
                stand_in
                    .put(&title, fields.collect())
                    .expect("a JSON object has each title once");
            }
            Ok(stand_in)
        }

        /// Makes one item, with an id counting adds from 1; returns the id.
        fn put(&self, title: &str, fields: Vec<Field>) -> Result<String, SecretsError> {
            let mut items = self.items.lock().unwrap();
            if items.contains_key(title) {
                return Err(SecretsError::Taken(title.to_owned()));
            }
            let n = self.adds.fetch_add(1, Ordering::Relaxed) + 1;
            let id = format!("stand-in-{n}");
            let item = Item {
                id: id.clone(),
                fields,
                archived: false,
            };
            items.insert(title.to_owned(), item);
            Ok(id)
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
            self.put(title, fields)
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
            let id = self.with(title, |item| Ok(item.id.clone()))?;
            self.items.lock().unwrap().remove(title);
            Ok(id)
        }

        async fn share(
            &self,
            title: &str,
            _addresses: &[String],
            _expires: Duration,
            _once: bool,
        ) -> Result<(String, String), SecretsError> {
            self.with(title, |item| {
                Ok((item.id.clone(), format!("https://share.invalid/{title}")))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Field, Secret, Secrets, SecretsError, StandIn, Used, Vault};

    fn field(label: &str, value: &str, concealed: bool) -> Field {
        Field {
            label: label.to_owned(),
            value: Secret(value.to_owned()),
            concealed,
        }
    }

    fn values(used: Vec<Used>) -> Vec<(String, String)> {
        let pair = |used: Used| (used.item, used.value.0);
        used.into_iter().map(pair).collect()
    }

    fn pair(item: &str, value: &str) -> (String, String) {
        (item.to_owned(), value.to_owned())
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
            [
                pair("stand-in-1", "second-password-value"),
                pair("stand-in-1", "person@example.com")
            ]
        );
        assert!(matches!(
            vault.r#use(&[("mail", "token")]).await,
            Err(SecretsError::NoField { title, label }) if title == "mail" && label == "token"
        ));

        let friend = ["friend@example.com".to_owned()];
        let link = vault
            .share("mail", &friend, Duration::from_secs(3600), false)
            .await;
        let (item, link) = link.unwrap();
        assert_eq!(item, id);
        assert!(link.contains("mail"));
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
        let id = vault
            .add(
                "key",
                vec![field("credential", "a-key-of-some-length", true)],
            )
            .await
            .unwrap();
        assert_eq!(vault.delete("key").await.unwrap(), id);
        assert!(vault.list(None).await.unwrap().is_empty());
        assert!(vault.add("key", Vec::new()).await.is_ok());
    }

    #[tokio::test]
    async fn a_vault_hands_the_item_and_its_value_and_refuses_a_short_one() {
        let items = StandIn::default();
        let key = vec![field("credential", "a-key-of-some-length", true)];
        items.add("key", key).await.unwrap();
        items
            .add("pin", vec![field("code", "1234567", true)])
            .await
            .unwrap();
        let vault = Vault::StandIn {
            name: "tests".to_owned(),
            items,
        };
        assert_eq!(vault.name(), "tests");

        let used = vault.r#use(&[("key", "credential")]).await.unwrap();
        assert_eq!(values(used), [pair("stand-in-1", "a-key-of-some-length")]);
        let short = vault.r#use(&[("key", "credential"), ("pin", "code")]).await;
        assert_eq!(
            short.err().unwrap().to_string(),
            "The value of \"pin\" is too short to be used"
        );
    }
}
