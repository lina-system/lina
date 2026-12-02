use std::time::Duration;

use lina_core::store::{AgentId, Store};
use lina_core::work;

use crate::{Error, required};

/// How long a join code works.
const VALID: Duration = Duration::from_secs(600);

/// The keeper and the core's URL; both flags must be given.
fn parse<'a>(flags: &[&'a str]) -> Result<(&'a str, &'a str), Error> {
    let mut keeper = None;
    let mut core = None;
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        match flag {
            "--keeper" => keeper = Some(value),
            "--core" => core = Some(value),
            _ => return Err(Error::Usage),
        }
    }
    keeper.zip(core).ok_or(Error::Usage)
}

/// Prints the command that joins the new machine. With the app's connection string: the work module writes with
/// lina_app's rights.
pub async fn invite(name: &str, flags: &[&str]) -> Result<(), Error> {
    let (keeper, core) = parse(flags)?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system random source");
    let code: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let keeper = AgentId::new(keeper);
    store
        .shared(async |transaction| {
            work::machine_invite(transaction, name, &keeper, &code, VALID).await
        })
        .await?;
    println!("lina-runner join {core} {code}");
    Ok(())
}
