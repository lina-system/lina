//! `lina-core secrets check` (lina#1666, "The token" of docs/design/secrets.md) through the real binary, against the
//! script that answers as `op` does: it prints the number of items, the number of vaults when the token reaches more
//! than one, and else the backend's own line with the token masked.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

use serde_json::{Value, json};

const TOKEN: &str = "ops_synthetic-service-token";

/// The folder of one test: the script as `op`, the token it takes, two items and these vaults.
struct Fake(PathBuf);

impl Fake {
    fn new(name: &str, vaults: &[&str]) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("secrets-check-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("items")).unwrap();
        fs::create_dir_all(folder.join("archive")).unwrap();
        // A link, not a copy, as in op.rs's tests: a copy can be open for writing in another test's child.
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op"),
            folder.join("op"),
        )
        .unwrap();
        fs::write(folder.join("token"), TOKEN).unwrap();
        for (id, title) in [("mailid1", "mail"), ("bankid1", "bank")] {
            fs::write(folder.join("items").join(id), item(id, title).to_string()).unwrap();
        }
        let vaults: Vec<Value> = vaults
            .iter()
            .map(|name| json!({"id": format!("{name}id"), "name": name, "content_version": 1}))
            .collect();
        fs::write(folder.join("vaults"), Value::from(vaults).to_string()).unwrap();
        Self(folder)
    }

    /// The check with only PATH, HOME and this token in its environment.
    fn check(&self, token: &str) -> Output {
        let real = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.0.clone()).chain(std::env::split_paths(&real)),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(["secrets", "check", "--secrets", "Shared"])
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.0)
            .env("LINA_SECRETS_TOKEN", token)
            .output()
            .unwrap()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An item as `op item get --format json` prints it.
fn item(id: &str, title: &str) -> Value {
    json!({
        "id": id,
        "title": title,
        "version": 1,
        "vault": {"id": "Sharedid", "name": "Shared"},
        "category": "LOGIN",
        "fields": [{
            "id": "password",
            "type": "CONCEALED",
            "purpose": "PASSWORD",
            "label": "password",
            "value": format!("{title}-password-value"),
            "reference": format!("op://Shared/{id}/password"),
        }],
    })
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

#[test]
fn a_token_of_one_vault_prints_the_items_alone() {
    let fake = Fake::new("one", &["Shared"]);

    let output = fake.check(TOKEN);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "items 2\n");
}

#[test]
fn a_token_of_two_vaults_prints_both_numbers() {
    let fake = Fake::new("two", &["Shared", "Private"]);

    let output = fake.check(TOKEN);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "items 2\nvaults 2\n");
}

#[test]
fn a_refused_token_exits_1_with_the_backends_line_and_the_token_masked() {
    let fake = Fake::new("refused", &["Shared"]);
    let wrong = "ops_wrong-service-token";

    let output = fake.check(wrong);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stdout(&output), "");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "lina-core: The secrets backend did not answer: [ERROR] 2026/12/04 09:00:00 invalid service account token \
         «redacted-secret». Nothing was read.\n"
    );
}
