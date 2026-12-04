//! `lina-core secrets check` (docs/design/secrets.md, "The token"): one `list` with the vault and the token the core
//! starts with, so the operator sees the number of items or the backend's own line before an agent needs either.

use std::env;

use lina_core::work::secrets::{Account, Op, Secret, Secrets as _};

use crate::{Error, required};

pub async fn run(flags: &[&str]) -> Result<(), Error> {
    let &["--secrets", vault] = flags else {
        return Err(Error::Usage);
    };
    let account = Account {
        vault: vault.to_owned(),
        token: Secret::from(required("LINA_SECRETS_TOKEN")?),
    };
    let op = Op::new(
        account,
        env::var_os("PATH").unwrap_or_default(),
        env::var_os("HOME").unwrap_or_default(),
    );
    println!("items {}", op.list(None).await?.len());
    // A token that reaches more than the one vault is wider than the install needs.
    let vaults = op.vaults().await?;
    if vaults > 1 {
        println!("vaults {vaults}");
    }
    Ok(())
}
