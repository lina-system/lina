//! 1Password CLI (`op`) backend: isolated env, stdin item payloads, and token redaction on read errors.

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

const LIMIT: Duration = Duration::from_secs(30);

pub struct Op {
    vault: String,
    token: Secret,
    path: OsString,
    home: OsString,
    /// Serializes writes because `change` reads-modifies-writes and `add` checks title existence first.
    writing: tokio::sync::Mutex<()>,
}

enum Failed {
    Late,
    Line(String),
    Sent(String),
}

impl Failed {
    fn read(self) -> SecretsError {
        match self {
            Failed::Late => {
                SecretsError::Away(format!("op did not end within {} seconds", LIMIT.as_secs()))
            }
            Failed::Line(line) | Failed::Sent(line) => SecretsError::Away(line),
        }
    }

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

#[derive(Deserialize)]
struct Listed {
    id: String,
    title: String,
}

#[derive(Deserialize)]
struct Made {
    id: String,
}

#[derive(Deserialize)]
struct Item {
    fields: Vec<Got>,
}

#[derive(Deserialize)]
struct Got {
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

fn field_json(field: &Field) -> Value {
    let kind = if field.concealed {
        "CONCEALED"
    } else {
        "STRING"
    };
    json!({"label": field.label, "type": kind, "value": field.value.0})
}

impl Op {
    pub fn new(account: Account, path: OsString, home: OsString) -> Self {
        Self {
            vault: account.vault,
            token: account.token,
            path,
            home,
            writing: tokio::sync::Mutex::new(()),
        }
    }

    pub fn vault(&self) -> &str {
        &self.vault
    }

    pub async fn vaults(&self) -> Result<usize, SecretsError> {
        let stdout = self.read(&["vault", "list", "--format", "json"]).await?;
        Ok(parse::<Vec<IgnoredAny>>(&stdout)?.len())
    }

    /// Runs `op`; when sending an item on stdin, stderr is discarded so unmasked secret spellings cannot leak.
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
            .map_err(|e| line(format!("op did not start: {e}")))?;
        let stdin = child.stdin.take();
        let input = item.map(Value::to_string);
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
        let output = output.map_err(|e| line(e.to_string()))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().map(str::trim).rfind(|l| !l.is_empty());
        Err(line(last.map_or_else(
            || format!("op ended with {}", output.status),
            str::to_owned,
        )))
    }

    async fn read(&self, args: &[&str]) -> Result<Vec<u8>, SecretsError> {
        self.call(args, None).await.map_err(Failed::read)
    }

    async fn write(
        &self,
        title: &str,
        args: &[&str],
        item: Option<&Value>,
    ) -> Result<Vec<u8>, SecretsError> {
        self.call(args, item).await.map_err(|f| f.write(title))
    }

    async fn items(&self, archived: bool) -> Result<Vec<Listed>, SecretsError> {
        let mut args = vec!["item", "list", "--vault", self.vault.as_str()];
        if archived {
            args.push("--include-archive");
        }
        args.extend(["--format", "json"]);
        parse(&self.read(&args).await?)
    }

    async fn get<T: DeserializeOwned>(&self, id: &str) -> Result<T, SecretsError> {
        parse(
            &self
                .read(&[
                    "item",
                    "get",
                    id,
                    "--vault",
                    &self.vault,
                    "--format",
                    "json",
                ])
                .await?,
        )
    }

    async fn id(&self, title: &str) -> Result<String, SecretsError> {
        Ok(resolve(&self.items(false).await?, title)?.to_owned())
    }

    async fn remove(&self, title: &str, archive: bool) -> Result<String, SecretsError> {
        let _writing = self.writing.lock().await;
        let id = self.id(title).await?;
        let mut args = vec!["item", "delete", &id, "--vault", &self.vault];
        if archive {
            args.push("--archive");
        }
        self.write(title, &args, None).await?;
        Ok(id)
    }
}

impl Secrets for Op {
    async fn list(&self, title: Option<&str>) -> Result<Vec<String>, SecretsError> {
        let items = self.items(false).await?;
        let Some(title) = title else {
            return Ok(items.into_iter().map(|i| i.title).collect());
        };
        let item: Item = self.get(resolve(&items, title)?).await?;
        Ok(item.fields.into_iter().map(|f| f.label).collect())
    }

    async fn r#use(&self, pairs: &[(&str, &str)]) -> Result<Vec<Used>, SecretsError> {
        let items = self.items(false).await?;
        // Resolve every title before any `get` so missing or doubled titles read nothing.
        let ids = pairs
            .iter()
            .map(|&(t, _)| resolve(&items, t))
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
                    .filter(|f| f.label == label)
                    .find_map(|f| f.value.clone())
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
        if self.items(true).await?.iter().any(|i| i.title == title) {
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
        // Creation may have succeeded on op's side, so an unreadable id is Unanswered, not NotWritten.
        serde_json::from_slice::<Made>(&answer)
            .map(|m| m.id)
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
        // Send the whole item back so existing fields and types stay intact.
        match fields.iter_mut().find(|kept| kept["label"] == field.label) {
            Some(kept) => kept["value"] = Value::String(field.value.0),
            None => fields.push(field_json(&field)),
        }
        self.write(
            title,
            &["item", "edit", &id, "--vault", &self.vault],
            Some(&item),
        )
        .await?;
        Ok(id)
    }

    async fn archive(&self, title: &str) -> Result<String, SecretsError> {
        self.remove(title, true).await
    }

    async fn delete(&self, title: &str) -> Result<String, SecretsError> {
        self.remove(title, false).await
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

    struct Fake(PathBuf);

    impl Fake {
        fn new(items: &[Value]) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("lina-core-op-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir_all(dir.join("items")).unwrap();
            fs::create_dir_all(dir.join("archive")).unwrap();
            // Symlink instead of copy so parallel tests never hit ETXTBSY on a freshly written binary.
            std::os::unix::fs::symlink(SCRIPT, dir.join("op")).unwrap();
            fs::write(dir.join("token"), TOKEN).unwrap();
            let fake = Self(dir);
            for item in items {
                fake.seed(item);
            }
            fake
        }

        fn seed(&self, item: &Value) {
            fs::write(
                self.0.join("items").join(item["id"].as_str().unwrap()),
                item.to_string(),
            )
            .unwrap();
        }

        fn mark(&self, name: &str) {
            fs::write(self.0.join(name), "").unwrap();
        }

        fn op(&self, token: &str) -> Op {
            let real = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(self.0.clone()).chain(std::env::split_paths(&real)),
            )
            .unwrap();
            Op::new(
                Account {
                    vault: VAULT.into(),
                    token: Secret(token.into()),
                },
                path,
                self.0.clone().into(),
            )
        }

        fn lines(&self, file: &str) -> Vec<String> {
            fs::read_to_string(self.0.join(file))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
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

    fn login_with(id: &str, title: &str, pw: &str) -> Value {
        let f = |purpose, kind, label, value: String| {
            json!({"id": label, "type": kind, "purpose": purpose, "label": label, "value": value,
                   "reference": format!("op://{VAULT}/{id}/{label}")})
        };
        json!({
            "id": id, "title": title, "version": 1, "vault": {"id": "vaultid1", "name": VAULT}, "category": "LOGIN",
            "fields": [f("USERNAME", "STRING", "username", format!("{id}@example.com")),
                       f("PASSWORD", "CONCEALED", "password", pw.to_owned())]
        })
    }

    fn login(id: &str, title: &str) -> Value {
        login_with(id, title, &format!("{id}-password"))
    }

    fn field(label: &str, value: &str, concealed: bool) -> Field {
        Field {
            label: label.into(),
            value: Secret(value.into()),
            concealed,
        }
    }

    fn vals(used: Vec<Used>) -> Vec<String> {
        used.into_iter().map(|u| u.value.0).collect()
    }

    fn err<T>(result: Result<T, SecretsError>) -> String {
        result.err().expect("the operation succeeded").to_string()
    }

    #[tokio::test]
    async fn op_env_vault_flag_and_token_redaction() {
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
        assert!(names.iter().any(|n| n == "OP_SERVICE_ACCOUNT_TOKEN"));
        let others: Vec<_> = names
            .iter()
            .filter(|n| !allowed.contains(&n.as_str()))
            .collect();
        assert!(others.is_empty(), "{others:?}");
        let calls = fake.calls();
        assert_eq!(calls.len(), 5);
        assert!(
            calls
                .iter()
                .all(|c| c.starts_with("item ") && c.contains(" --vault Shared"))
        );

        let wrong = "ops_wrong-service-token";
        let refused = err(fake.op(wrong).list(None).await);
        assert!(
            refused.starts_with("The secrets backend did not answer: [ERROR] "),
            "{refused}"
        );
        assert!(
            refused.contains(redact::SECRET) && !refused.contains(wrong),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn title_resolution_and_vault_short_value_check() {
        let fake = Fake::new(&[
            login("mailid1", "mail"),
            login("bankid1", "bank"),
            login_with("pinid1", "pin", "1234567"),
        ]);
        let op = fake.op(TOKEN);

        let used = op
            .r#use(&[
                ("bank", "password"),
                ("mail", "username"),
                ("bank", "username"),
            ])
            .await
            .unwrap();
        assert_eq!(
            used.iter().map(|u| u.item.as_str()).collect::<Vec<_>>(),
            ["bankid1", "mailid1", "bankid1"]
        );
        assert_eq!(
            vals(used),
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
            err(op.r#use(&[("mail", "token")]).await),
            r#""mail" has no field "token""#
        );
        assert_eq!(
            err(op
                .r#use(&[("mail", "password"), ("shop", "password")])
                .await),
            r#"No item is titled "shop" in this install's vault."#
        );

        let vault = Vault::Op(fake.op(TOKEN));
        assert_eq!(vault.name(), VAULT);
        let used = vault.r#use(&[("mail", "password")]).await.unwrap();
        assert_eq!(used[0].item, "mailid1");
        assert_eq!(vals(used), ["mailid1-password"]);
        assert_eq!(
            err(vault
                .r#use(&[("mail", "password"), ("pin", "password")])
                .await),
            r#"The value of "pin" is too short to be used"#
        );

        fake.seed(&login("mailid2", "mail"));
        let before = fake.calls().len();
        assert_eq!(
            err(op
                .r#use(&[("bank", "password"), ("mail", "password")])
                .await),
            r#"2 items are titled "mail""#
        );
        assert_eq!(
            fake.calls()[before..],
            ["item list --vault Shared --format json"]
        );
    }

    #[tokio::test]
    async fn writes_use_stdin_only_and_concurrent_changes_keep_all_fields() {
        let fake = Fake::new(&[]);
        let op = fake.op(TOKEN);
        assert_eq!(
            op.add(
                "site",
                vec![
                    field("username", "person@example.com", false),
                    field("password", "first-password-value", true)
                ]
            )
            .await
            .unwrap(),
            "created2"
        );
        assert_eq!(
            op.change("site", field("password", "second-password-value", true))
                .await
                .unwrap(),
            "created2"
        );
        assert_eq!(
            op.change("site", field("api key", "an-api-key-value", true))
                .await
                .unwrap(),
            "created2"
        );

        let calls = fake.calls().join("\n");
        for v in [
            "person@example.com",
            "first-password-value",
            "second-password-value",
            "an-api-key-value",
        ] {
            assert!(!calls.contains(v), "{calls}");
        }
        assert_eq!(
            op.list(Some("site")).await.unwrap(),
            ["username", "password", "api key"]
        );
        assert_eq!(
            vals(
                op.r#use(&[
                    ("site", "password"),
                    ("site", "api key"),
                    ("site", "username")
                ])
                .await
                .unwrap()
            ),
            [
                "second-password-value",
                "an-api-key-value",
                "person@example.com"
            ]
        );

        let fake = Fake::new(&[login("mailid1", "mail")]);
        let op = fake.op(TOKEN);
        let (u, p) = tokio::join!(
            op.change("mail", field("username", "new@example.com", false)),
            op.change("mail", field("password", "new-mail-password", true)),
        );
        u.unwrap();
        p.unwrap();
        assert_eq!(
            vals(
                op.r#use(&[("mail", "username"), ("mail", "password")])
                    .await
                    .unwrap()
            ),
            ["new@example.com", "new-mail-password"]
        );
    }

    #[tokio::test]
    async fn failed_writes_archive_share_delete_and_hang() {
        let fake = Fake::new(&[login("mailid1", "mail")]);
        fake.mark("refuse");
        let op = fake.op(TOKEN);
        let value = "new-<mail>&\"value\"\nline";
        assert_eq!(
            err(op.change("mail", field("password", value, true)).await),
            r#"The write to "mail" failed: op ended with exit status: 1."#
        );
        assert_eq!(
            err(op.add("site", vec![field("password", value, true)]).await),
            r#"The write to "site" failed: op ended with exit status: 1."#
        );

        let fake = Fake::new(&[login("mailid1", "mail"), login("bankid1", "bank")]);
        let op = fake.op(TOKEN);
        assert_eq!(op.archive("bank").await.unwrap(), "bankid1");
        assert_eq!(op.list(None).await.unwrap(), ["mail"]);
        assert_eq!(
            err(op
                .add("bank", vec![field("password", "other-bank-password", true)])
                .await),
            r#"An item is already titled "bank" in this install's vault."#
        );
        assert_eq!(
            op.share(
                "mail",
                &["a@example.com".into(), "b@example.com".into()],
                Duration::from_secs(3600),
                true
            )
            .await
            .unwrap(),
            (
                "mailid1".into(),
                "https://share.example.invalid/s#mailid1".into()
            )
        );
        assert_eq!(
            fake.calls().last().unwrap(),
            "item share mailid1 --vault Shared --emails a@example.com,b@example.com --expires-in 3600s --view-once"
        );
        assert_eq!(op.delete("mail").await.unwrap(), "mailid1");
        assert!(op.list(None).await.unwrap().is_empty());
        assert_eq!(
            err(op.r#use(&[("mail", "password")]).await),
            r#"No item is titled "mail" in this install's vault."#
        );

        let fake = Fake::new(&[login("mailid1", "mail")]);
        fake.mark("hang");
        let op = fake.op(TOKEN);
        let change = tokio::spawn(async move {
            op.change("mail", field("password", "new-mail-password", true))
                .await
        });
        let edits = || {
            fake.calls()
                .iter()
                .filter(|c| c.starts_with("item edit "))
                .count()
        };
        while edits() == 0 {
            assert!(!change.is_finished(), "the change ended before its edit");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::pause();
        tokio::time::advance(LIMIT).await;
        assert_eq!(
            err(change.await.unwrap()),
            r#"The secrets backend did not answer. "mail" may or may not have been changed. List the vault to see."#
        );
        assert_eq!(edits(), 1);
    }
}
