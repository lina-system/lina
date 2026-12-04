//! The backend that runs 1Password's command-line program `op` (docs/design/secrets.md, "The interface"). Each call
//! has an environment of its own and names the vault, a value goes in on standard input and never as an argument, and
//! the child's error line is masked for the token before it leaves this module. A call that sends an item reads no
//! error output at all, since a mask cannot know every spelling in which the child may repeat a value.

use std::collections::HashMap;
use std::ffi::OsString;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::{Account, Field, Secret, Secrets, SecretsError, Used};
use crate::redact;

/// How long one call of `op` may take, the write of its input included.
const LIMIT: Duration = Duration::from_secs(30);

/// The backend that runs `op` as a child process.
pub struct Op {
    vault: String,
    token: Secret,
    path: OsString,
    home: OsString,
    /// Held for the whole of a write: a `change` reads the item and sends it back whole, and an `add` checks the
    /// titles and then creates, so two at once could lose a field or make two items of one title.
    writing: tokio::sync::Mutex<()>,
}

/// Why a call of `op` gave no answer.
enum Failed {
    /// It did not end within [`LIMIT`].
    Late,
    /// It did not start or it failed: its line, masked for the token.
    Line(String),
    /// A call that sent an item did not start or failed: what the core knows without the child's error output.
    Sent(String),
}

impl Failed {
    /// A read that failed read nothing, whatever the cause.
    fn read(self) -> SecretsError {
        match self {
            Failed::Late => {
                SecretsError::Away(format!("op did not end within {} seconds", LIMIT.as_secs()))
            }
            Failed::Line(line) | Failed::Sent(line) => SecretsError::Away(line),
        }
    }

    /// A write that was sent and never answered may have changed the item.
    fn write(self, title: &str) -> SecretsError {
        match self {
            Failed::Late => SecretsError::Unanswered(title.to_owned()),
            Failed::Line(line) => SecretsError::Away(line),
            Failed::Sent(why) => SecretsError::NotWritten {
                title: title.to_owned(),
                why,
            },
        }
    }
}

/// An item as `op item list` gives it.
#[derive(Deserialize)]
struct Listed {
    id: String,
    title: String,
}

/// An item as `op item create` answers it.
#[derive(Deserialize)]
struct Made {
    id: String,
}

/// An item as `op item get` gives it.
#[derive(Deserialize)]
struct Item {
    fields: Vec<Got>,
}

/// One field of an [`Item`]; a field with no value has none to use.
#[derive(Deserialize)]
struct Got {
    // A field may have no label.
    #[serde(default)]
    label: String,
    value: Option<String>,
}

fn not_json() -> SecretsError {
    SecretsError::Away("op answered what is not JSON".to_owned())
}

fn parse<T: DeserializeOwned>(stdout: &[u8]) -> Result<T, SecretsError> {
    serde_json::from_slice(stdout).map_err(|_| not_json())
}

/// The id of the one item titled `title`; the core never chooses between two.
fn resolve<'a>(items: &'a [Listed], title: &str) -> Result<&'a str, SecretsError> {
    let mut titled = items.iter().filter(|item| item.title == title);
    match (titled.next(), titled.count()) {
        (None, _) => Err(SecretsError::Missing(title.to_owned())),
        (Some(item), 0) => Ok(&item.id),
        (Some(_), more) => Err(SecretsError::Doubled {
            count: more + 1,
            title: title.to_owned(),
        }),
    }
}

/// A new field as an item's JSON holds it.
fn field_json(field: &Field) -> Value {
    let kind = if field.concealed {
        "CONCEALED"
    } else {
        "STRING"
    };
    json!({"label": field.label, "type": kind, "value": field.value.0})
}

impl Op {
    /// `path` and `home` are the PATH and HOME `op` runs with.
    pub fn new(account: Account, path: OsString, home: OsString) -> Self {
        Self {
            vault: account.vault,
            token: account.token,
            path,
            home,
            writing: tokio::sync::Mutex::new(()),
        }
    }

    /// The name of the vault every call names.
    pub fn vault(&self) -> &str {
        &self.vault
    }

    /// How many vaults the token reaches.
    pub async fn vaults(&self) -> Result<usize, SecretsError> {
        let stdout = self.read(&["vault", "list", "--format", "json"]).await?;
        Ok(parse::<Vec<IgnoredAny>>(&stdout)?.len())
    }

    /// Runs `op` once with `args`, and `item` on its standard input. With no item its line is masked for the token;
    /// with one its error output is never read, and a failure says only what the core knows.
    async fn call(&self, args: &[&str], item: Option<&Value>) -> Result<Vec<u8>, Failed> {
        let token = &self.token.0;
        let line = |text: String| match item {
            Some(_) => Failed::Sent(text),
            None => Failed::Line(redact::exact(std::slice::from_ref(token), &text)),
        };
        let mut child = Command::new("op")
            .args(args)
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", &self.home)
            .env("OP_SERVICE_ACCOUNT_TOKEN", &self.token.0)
            .stdin(if item.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(if item.is_some() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| line(format!("op did not start: {error}")))?;
        let stdin = child.stdin.take();
        let input = item.map(Value::to_string);
        // Written while the output is read, and closed once written, which is the end of the input. A failed write
        // is no failure of its own: op that stopped reading either failed on it, and its exit status says so, or
        // needed no more.
        let write = async move {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                let _ = stdin.write_all(input.as_bytes()).await;
            }
        };
        let (_, output) = tokio::time::timeout(LIMIT, async {
            tokio::join!(write, child.wait_with_output())
        })
        .await
        .map_err(|_| Failed::Late)?;
        let output = output.map_err(|error| line(error.to_string()))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().map(str::trim).rfind(|line| !line.is_empty());
        Err(line(last.map_or_else(
            || format!("op ended with {}", output.status),
            str::to_owned,
        )))
    }

    async fn read(&self, args: &[&str]) -> Result<Vec<u8>, SecretsError> {
        self.call(args, None).await.map_err(Failed::read)
    }

    /// The one write of an operation on the item titled `title`.
    async fn write(
        &self,
        title: &str,
        args: &[&str],
        item: Option<&Value>,
    ) -> Result<Vec<u8>, SecretsError> {
        self.call(args, item)
            .await
            .map_err(|failed| failed.write(title))
    }

    /// The vault's live items, and with `archived` its archived ones as well.
    async fn items(&self, archived: bool) -> Result<Vec<Listed>, SecretsError> {
        let mut args = vec!["item", "list", "--vault", self.vault.as_str()];
        if archived {
            args.push("--include-archive");
        }
        args.extend(["--format", "json"]);
        parse(&self.read(&args).await?)
    }

    async fn get<T: DeserializeOwned>(&self, id: &str) -> Result<T, SecretsError> {
        let args = [
            "item",
            "get",
            id,
            "--vault",
            &self.vault,
            "--format",
            "json",
        ];
        parse(&self.read(&args).await?)
    }

    /// The id of the one live item titled `title`.
    async fn id(&self, title: &str) -> Result<String, SecretsError> {
        Ok(resolve(&self.items(false).await?, title)?.to_owned())
    }
}

impl Secrets for Op {
    async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
        let items = self.items(false).await?;
        let Some(title) = title else {
            return Ok(items.into_iter().map(|item| item.title).collect());
        };
        let item: Item = self.get(resolve(&items, title)?).await?;
        Ok(item.fields.into_iter().map(|field| field.label).collect())
    }

    async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Used>, SecretsError> {
        let items = self.items(false).await?;
        // Every title first, so a missing or doubled one reads nothing.
        let ids = pairs
            .iter()
            .map(|&(title, _)| resolve(&items, title))
            .collect::<Result<Vec<_>, _>>()?;
        let mut read: HashMap<&str, Item> = HashMap::new();
        for &id in &ids {
            if !read.contains_key(id) {
                read.insert(id, self.get(id).await?);
            }
        }
        pairs
            .iter()
            .zip(&ids)
            .map(|(&(title, label), id)| {
                read[id]
                    .fields
                    .iter()
                    .filter(|field| field.label == label)
                    .find_map(|field| field.value.clone())
                    .map(|value| Used {
                        item: (*id).to_owned(),
                        value: Secret(value),
                    })
                    .ok_or_else(|| SecretsError::NoField {
                        title: title.to_owned(),
                        label: label.to_owned(),
                    })
            })
            .collect()
    }

    async fn add(&self, title: &str, fields: Vec<Field>) -> Result<String, SecretsError> {
        let _writing = self.writing.lock().await;
        if self
            .items(true)
            .await?
            .iter()
            .any(|item| item.title == title)
        {
            return Err(SecretsError::Taken(title.to_owned()));
        }
        let fields: Vec<Value> = fields.iter().map(field_json).collect();
        let item = json!({"title": title, "category": "LOGIN", "fields": fields});
        let args = [
            "item",
            "create",
            "--vault",
            &self.vault,
            "--format",
            "json",
            "-",
        ];
        let answer = self.write(title, &args, Some(&item)).await?;
        // The item may have been made, so an answer with no id is no answer, not a write that was refused.
        serde_json::from_slice::<Made>(&answer)
            .map(|made| made.id)
            .map_err(|_| SecretsError::Unanswered(title.to_owned()))
    }

    async fn change(&self, title: &str, field: Field) -> Result<String, SecretsError> {
        let _writing = self.writing.lock().await;
        let id = self.id(title).await?;
        let mut item: Value = self.get(&id).await?;
        let fields = item
            .get_mut("fields")
            .and_then(Value::as_array_mut)
            .ok_or_else(not_json)?;
        // The whole item goes back, so no other field can change, and a set field keeps its type.
        match fields.iter_mut().find(|kept| kept["label"] == field.label) {
            Some(kept) => kept["value"] = Value::String(field.value.0),
            None => fields.push(field_json(&field)),
        }
        let args = ["item", "edit", &id, "--vault", &self.vault];
        self.write(title, &args, Some(&item)).await?;
        Ok(id)
    }

    async fn archive(&self, title: &str) -> Result<String, SecretsError> {
        let _writing = self.writing.lock().await;
        let id = self.id(title).await?;
        let args = ["item", "delete", &id, "--vault", &self.vault, "--archive"];
        self.write(title, &args, None).await?;
        Ok(id)
    }

    async fn delete(&self, title: &str) -> Result<String, SecretsError> {
        let _writing = self.writing.lock().await;
        let id = self.id(title).await?;
        let args = ["item", "delete", &id, "--vault", &self.vault];
        self.write(title, &args, None).await?;
        Ok(id)
    }

    async fn share(
        &self,
        title: &str,
        addresses: &[String],
        expires: Duration,
        once: bool,
    ) -> Result<(String, String), SecretsError> {
        let id = self.id(title).await?;
        let emails = addresses.join(",");
        let expires = format!("{}s", expires.as_secs());
        let mut args = vec![
            "item",
            "share",
            &id,
            "--vault",
            &self.vault,
            "--emails",
            &emails,
            "--expires-in",
            &expires,
        ];
        if once {
            args.push("--view-once");
        }
        let link = self.write(title, &args, None).await?;
        Ok((id, String::from_utf8_lossy(&link).trim().to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::work::secrets::Vault;

    const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op");
    const TOKEN: &str = "ops_synthetic-service-token";
    const VAULT: &str = "Shared";

    /// A folder with the script as `op`, the token it takes and these items; removed when dropped.
    struct Fake(PathBuf);

    impl Fake {
        fn new(items: &[Value]) -> Self {
            let folder = std::env::temp_dir()
                .join(format!("lina-core-op-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir_all(folder.join("items")).unwrap();
            fs::create_dir_all(folder.join("archive")).unwrap();
            // A link, not a copy: a fresh copy is open for writing in a child another test thread forks, and the
            // kernel will not run a file open for writing.
            std::os::unix::fs::symlink(SCRIPT, folder.join("op")).unwrap();
            fs::write(folder.join("token"), TOKEN).unwrap();
            let fake = Self(folder);
            for item in items {
                fake.seed(item);
            }
            fake
        }

        fn seed(&self, item: &Value) {
            let file = self.0.join("items").join(item["id"].as_str().unwrap());
            fs::write(file, item.to_string()).unwrap();
        }

        /// A file beside the script that changes how it answers.
        fn mark(&self, name: &str) {
            fs::write(self.0.join(name), "").unwrap();
        }

        /// The backend with this token, the script first on its PATH.
        fn op(&self, token: &str) -> Op {
            let real = std::env::var_os("PATH").unwrap_or_default();
            let folders = std::iter::once(self.0.clone()).chain(std::env::split_paths(&real));
            let account = Account {
                vault: VAULT.to_owned(),
                token: Secret(token.to_owned()),
            };
            Op::new(
                account,
                std::env::join_paths(folders).unwrap(),
                self.0.clone().into_os_string(),
            )
        }

        fn lines(&self, file: &str) -> Vec<String> {
            let text = fs::read_to_string(self.0.join(file)).unwrap_or_default();
            text.lines().map(str::to_owned).collect()
        }

        fn calls(&self) -> Vec<String> {
            self.lines("calls")
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// An item as `op item get --format json` prints it: its username is `<id>@example.com` and its password
    /// `<id>-password`.
    fn login(id: &str, title: &str) -> Value {
        let field = |purpose: &str, kind: &str, label: &str, value: String| {
            json!({
                "id": label,
                "type": kind,
                "purpose": purpose,
                "label": label,
                "value": value,
                "reference": format!("op://{VAULT}/{id}/{label}"),
            })
        };
        json!({
            "id": id,
            "title": title,
            "version": 1,
            "vault": {"id": "vaultid1", "name": VAULT},
            "category": "LOGIN",
            "fields": [
                field("USERNAME", "STRING", "username", format!("{id}@example.com")),
                field("PASSWORD", "CONCEALED", "password", format!("{id}-password")),
            ],
        })
    }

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

    fn error<T>(result: Result<T, SecretsError>) -> String {
        match result {
            Ok(_) => panic!("the operation succeeded"),
            Err(error) => error.to_string(),
        }
    }

    #[tokio::test]
    async fn op_runs_with_its_own_environment_and_every_item_call_names_the_vault() {
        let fake = Fake::new(&[login("mailid1", "mail")]);
        let op = fake.op(TOKEN);

        op.list(None).await.unwrap();
        op.list(Some("mail")).await.unwrap();
        op.r#use(&[("mail", "password")]).await.unwrap();

        let allowed = [
            "PATH",
            "HOME",
            "OP_SERVICE_ACCOUNT_TOKEN",
            "PWD",
            "OLDPWD",
            "SHLVL",
            "_",
        ];
        let names = fake.lines("env");
        assert!(names.iter().any(|name| name == "OP_SERVICE_ACCOUNT_TOKEN"));
        let others: Vec<_> = names
            .iter()
            .filter(|name| !allowed.contains(&name.as_str()))
            .collect();
        assert!(others.is_empty(), "{others:?}");
        let calls = fake.calls();
        assert_eq!(calls.len(), 5);
        let vault = format!(" --vault {VAULT}");
        assert!(
            calls
                .iter()
                .all(|call| call.starts_with("item ") && call.contains(&vault))
        );
    }

    #[tokio::test]
    async fn a_title_resolves_to_one_id_and_two_of_one_title_read_nothing() {
        let fake = Fake::new(&[login("mailid1", "mail"), login("bankid1", "bank")]);
        let op = fake.op(TOKEN);

        let pairs = [
            ("bank", "password"),
            ("mail", "username"),
            ("bank", "username"),
        ];
        let used = op.r#use(&pairs).await.unwrap();

        let items: Vec<&str> = used.iter().map(|used| used.item.as_str()).collect();
        assert_eq!(items, ["bankid1", "mailid1", "bankid1"]);
        assert_eq!(
            values(used),
            [
                "bankid1-password",
                "mailid1@example.com",
                "bankid1@example.com"
            ]
        );
        assert_eq!(
            fake.calls(),
            [
                "item list --vault Shared --format json",
                "item get bankid1 --vault Shared --format json",
                "item get mailid1 --vault Shared --format json",
            ]
        );
        assert_eq!(
            error(op.r#use(&[("mail", "token")]).await),
            r#""mail" has no field "token""#
        );
        assert_eq!(
            error(
                op.r#use(&[("mail", "password"), ("shop", "password")])
                    .await
            ),
            r#"No item is titled "shop" in this install's vault."#
        );

        fake.seed(&login("mailid2", "mail"));
        let before = fake.calls().len();
        assert_eq!(
            error(
                op.r#use(&[("bank", "password"), ("mail", "password")])
                    .await
            ),
            r#"2 items are titled "mail""#
        );
        assert_eq!(
            fake.calls()[before..],
            ["item list --vault Shared --format json"]
        );
    }

    #[tokio::test]
    async fn a_vault_over_op_hands_the_item_and_its_value_and_refuses_a_short_one() {
        let mut pin = login("pinid1", "pin");
        pin["fields"][1]["value"] = json!("1234567");
        let fake = Fake::new(&[login("mailid1", "mail"), pin]);
        let vault = Vault::Op(fake.op(TOKEN));
        assert_eq!(vault.name(), VAULT);

        let used = vault.r#use(&[("mail", "password")]).await.unwrap();
        assert_eq!(used[0].item, "mailid1");
        assert_eq!(values(used), ["mailid1-password"]);
        assert_eq!(
            error(
                vault
                    .r#use(&[("mail", "password"), ("pin", "password")])
                    .await
            ),
            r#"The value of "pin" is too short to be used"#
        );
    }

    #[tokio::test]
    async fn values_go_in_on_standard_input_and_never_as_an_argument() {
        let fake = Fake::new(&[]);
        let op = fake.op(TOKEN);
        let fields = vec![
            field("username", "person@example.com", false),
            field("password", "first-password-value", true),
        ];

        // The script names a new item after the number of calls it has had, the create's own included.
        assert_eq!(op.add("site", fields).await.unwrap(), "created2");
        let changed = field("password", "second-password-value", true);
        assert_eq!(op.change("site", changed).await.unwrap(), "created2");
        let added = field("api key", "an-api-key-value", true);
        assert_eq!(op.change("site", added).await.unwrap(), "created2");

        let calls = fake.calls().join("\n");
        for value in [
            "person@example.com",
            "first-password-value",
            "second-password-value",
            "an-api-key-value",
        ] {
            assert!(!calls.contains(value), "{calls}");
        }
        assert_eq!(
            op.list(Some("site")).await.unwrap(),
            ["username", "password", "api key"]
        );
        let used = op.r#use(&[
            ("site", "password"),
            ("site", "api key"),
            ("site", "username"),
        ]);
        assert_eq!(
            values(used.await.unwrap()),
            [
                "second-password-value",
                "an-api-key-value",
                "person@example.com"
            ]
        );
    }

    #[tokio::test]
    async fn two_changes_of_one_item_at_once_keep_both_fields() {
        let fake = Fake::new(&[login("mailid1", "mail")]);
        let op = fake.op(TOKEN);

        let (username, password) = tokio::join!(
            op.change("mail", field("username", "new@example.com", false)),
            op.change("mail", field("password", "new-mail-password", true)),
        );
        username.unwrap();
        password.unwrap();

        let used = op.r#use(&[("mail", "username"), ("mail", "password")]);
        assert_eq!(
            values(used.await.unwrap()),
            ["new@example.com", "new-mail-password"]
        );
    }

    #[tokio::test]
    async fn a_call_that_sends_no_item_keeps_the_backends_line_masked_for_the_token() {
        let fake = Fake::new(&[login("mailid1", "mail")]);

        let wrong = "ops_wrong-service-token";
        let refused = error(fake.op(wrong).list(None).await);
        assert!(
            refused.starts_with("The secrets backend did not answer: [ERROR] "),
            "{refused}"
        );
        assert!(refused.contains(redact::SECRET), "{refused}");
        assert!(!refused.contains(wrong), "{refused}");
    }

    #[tokio::test]
    async fn a_failed_write_of_an_item_carries_nothing_of_the_backends_output() {
        let fake = Fake::new(&[login("mailid1", "mail")]);
        fake.mark("refuse");
        let op = fake.op(TOKEN);
        // The script repeats the item it was sent as JSON with \u escapes, as HTML and quoted.
        let value = "new-<mail>&\"value\"\nline";

        let changed = op.change("mail", field("password", value, true)).await;
        let added = op.add("site", vec![field("password", value, true)]).await;

        assert_eq!(
            error(changed),
            r#"The write to "mail" failed: op ended with exit status: 1."#
        );
        assert_eq!(
            error(added),
            r#"The write to "site" failed: op ended with exit status: 1."#
        );
    }

    #[tokio::test]
    async fn an_archived_title_is_taken_a_deleted_item_is_gone_and_a_share_names_its_addresses() {
        let fake = Fake::new(&[login("mailid1", "mail"), login("bankid1", "bank")]);
        let op = fake.op(TOKEN);

        assert_eq!(op.archive("bank").await.unwrap(), "bankid1");
        assert_eq!(op.list(None).await.unwrap(), ["mail"]);
        assert_eq!(
            error(
                op.add("bank", vec![field("password", "other-bank-password", true)])
                    .await
            ),
            r#"An item is already titled "bank" in this install's vault."#
        );

        let addresses = ["a@example.com".to_owned(), "b@example.com".to_owned()];
        let shared = op
            .share("mail", &addresses, Duration::from_secs(3600), true)
            .await;
        assert_eq!(
            shared.unwrap(),
            (
                "mailid1".to_owned(),
                "https://share.example.invalid/s#mailid1".to_owned()
            )
        );
        assert_eq!(
            fake.calls().last().unwrap(),
            "item share mailid1 --vault Shared --emails a@example.com,b@example.com --expires-in 3600s --view-once"
        );

        assert_eq!(op.delete("mail").await.unwrap(), "mailid1");
        assert!(op.list(None).await.unwrap().is_empty());
        assert_eq!(
            error(op.r#use(&[("mail", "password")]).await),
            r#"No item is titled "mail" in this install's vault."#
        );
    }

    #[tokio::test]
    async fn a_write_with_no_answer_is_sent_once_and_may_have_changed_the_item() {
        let fake = Fake::new(&[login("mailid1", "mail")]);
        fake.mark("hang");
        let op = fake.op(TOKEN);
        let changed = field("password", "new-mail-password", true);
        let change = tokio::spawn(async move { op.change("mail", changed).await });
        let edits = || {
            fake.calls()
                .iter()
                .filter(|call| call.starts_with("item edit "))
                .count()
        };

        while edits() == 0 {
            assert!(!change.is_finished(), "the change ended before its edit");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::pause();
        tokio::time::advance(LIMIT).await;

        assert_eq!(
            error(change.await.unwrap()),
            r#"The secrets backend did not answer. "mail" may or may not have been changed. List the vault to see."#
        );
        assert_eq!(edits(), 1);
    }
}
