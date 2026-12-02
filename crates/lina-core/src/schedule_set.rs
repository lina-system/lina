use std::time::SystemTime;

use lina_core::schedule;
use lina_core::store::{AgentId, Store};
use lina_core::work::ScheduleChange;

use crate::{Error, required};

/// The fields `schedule set` was given; a field not given keeps its stored value.
fn parse<'a>(flags: &[&'a str]) -> Result<ScheduleChange<'a>, Error> {
    let mut change = ScheduleChange::default();
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        match (flag, value) {
            ("--cron", _) => change.cron = Some(value),
            ("--zone", _) => change.zone = Some(value),
            ("--prompt", _) => change.prompt = Some(value),
            ("--state", "on") => change.on = Some(true),
            ("--state", "off") => change.on = Some(false),
            _ => return Err(Error::Usage),
        }
    }
    Ok(change)
}

/// With the app's connection string: the work module writes with lina_app's rights.
pub async fn set(agent: &str, name: &str, flags: &[&str]) -> Result<(), Error> {
    let change = parse(flags)?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let now = SystemTime::now().into();
    schedule::set(&store, &AgentId::new(agent), name, change, now).await??;
    Ok(())
}
