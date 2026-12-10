use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::{Value, json};

use crate::{cli_ok, tmp_dir};

const TOKEN: &str = "ops_synthetic-service-token";
struct Fake(PathBuf);

impl Fake {
    fn new(name: &str, vaults: &[&str]) -> Self {
        let dir = tmp_dir(&format!("secrets-check-{name}"));
        for d in ["items", "archive"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op"),
            dir.join("op"),
        )
        .unwrap();
        fs::write(dir.join("token"), TOKEN).unwrap();
        for (id, t) in [("mailid1", "mail"), ("bankid1", "bank")] {
            let (v, r) = (
                format!("{t}-password-value"),
                format!("op://Shared/{id}/password"),
            );
            let item = json!({"id": id, "title": t, "version": 1, "vault": {"id": "Sharedid", "name": "Shared"}, "category": "LOGIN", "fields": [{"id": "password", "type": "CONCEALED", "purpose": "PASSWORD", "label": "password", "value": v, "reference": r}]});
            fs::write(dir.join("items").join(id), item.to_string()).unwrap();
        }
        let vs: Vec<Value> = vaults
            .iter()
            .map(|v| json!({"id": format!("{v}id"), "name": v, "content_version": 1}))
            .collect();
        fs::write(dir.join("vaults"), Value::from(vs).to_string()).unwrap();
        Self(dir)
    }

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

#[test]
fn a_token_of_one_vault_prints_the_items_alone() {
    eq! { cli_ok(&Fake::new("one", &["Shared"]).check(TOKEN)), "items 2\n" };
}

#[test]
fn a_token_of_two_vaults_prints_both_numbers() {
    eq! { cli_ok(&Fake::new("two", &["Shared", "Private"]).check(TOKEN)), "items 2\nvaults 2\n" };
}

#[test]
fn a_refused_token_exits_1_with_the_backends_line_and_the_token_masked() {
    let out = Fake::new("refused", &["Shared"]).check("ops_wrong-service-token");
    eq! { (out.status.code(), out.stdout.as_slice()), (Some(1), b"".as_slice()), "{out:?}" };
    eq! { String::from_utf8_lossy(&out.stderr), "lina-core: The secrets backend did not answer: [ERROR] 2026/12/04 09:00:00 invalid service account token «redacted-secret». Nothing was read.\n" };
}
