use crate::{
    PAUSE, check,
    folder::Folder,
    owner,
    protocol::{Core, Held, Report},
};
use lina_core::goals::check::Reading;
use lina_core::goals::{check::Request, delivery::Key};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::{fs, io};
use tokio::time::sleep;
use uuid::Uuid;

pub struct Pending {
    held: Held,
    checks: bool,
    body: Vec<u8>,
    pub file: Option<PathBuf>,
}
impl Pending {
    pub async fn prepare(
        root: &Path,
        task: Uuid,
        held: Held,
        report: &Report,
        checks: bool,
        durable: bool,
    ) -> Self {
        let body = Core::end_body(held, report, checks);
        let file = if durable {
            let dir = root.join("end-reports");
            let claim = lina_core::goals::resume::hash(held.claim.as_bytes());
            let name = format!("{}.{task}.{claim}", held.run);
            let save = || -> io::Result<()> {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)?;
                let bytes = Key::open(&dir)?.seal(&name, &body)?;
                owner::write_synced_atomic(&dir.join(&name), &bytes)?;
                fs::File::open(root)?.sync_all()
            };
            while save().is_err() {
                eprintln!("lina-node: could not retain end report for {}", held.run);
                sleep(PAUSE).await;
            }
            Some(dir.join(name))
        } else {
            None
        };
        Self {
            held,
            checks,
            body,
            file,
        }
    }
    pub async fn deliver(&self, core: &Core) -> Result<Option<Check>, crate::protocol::CallError> {
        let request = core
            .send_end(self.held, &self.body, self.checks, self.file.is_some())
            .await?;
        if let Some(request) = request {
            let check = Check {
                request,
                phase: Phase::Ready,
            };
            if let Some(path) = &self.file {
                check.save(path)?;
            }
            Ok(Some(check))
        } else {
            clear(self.file.as_deref())?;
            Ok(None)
        }
    }
}

#[derive(Deserialize, Serialize)]
pub enum Phase {
    Ready,
    Started,
    Observed(Reading),
}

#[derive(Deserialize, Serialize)]
pub struct Check {
    pub request: Request,
    pub phase: Phase,
}
impl Check {
    fn save(&self, path: &Path) -> io::Result<()> {
        let key = Key::open(path.parent().unwrap())?;
        let name = path.file_name().unwrap().to_str().unwrap();
        let bytes = key.seal(name, &serde_json::to_vec(self)?)?;
        owner::write_synced_atomic(path, &bytes)
    }
    pub fn advance(&mut self, path: Option<&Path>, phase: Phase) -> io::Result<()> {
        self.phase = phase;
        if let Some(path) = path {
            self.save(path)?;
        }
        Ok(())
    }
}

pub fn clear(path: Option<&Path>) -> io::Result<()> {
    if let Some(path) = path {
        if let Err(e) = fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        fs::File::open(path.parent().unwrap())?.sync_all()?;
    }
    Ok(())
}

pub fn restore(root: &Path, core: &Core) -> io::Result<()> {
    let dir = root.join("end-reports");
    if !dir.try_exists()? {
        return Ok(());
    }
    let files = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    for entry in files {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let root = root.to_owned();
        let core = core.clone();
        tokio::spawn(async move {
            let file = entry.path();
            loop {
                match resume(&root, &core, &file).await {
                    Ok(()) => break,
                    Err(e) => {
                        eprintln!("lina-node: could not resume end delivery: {}", e.kind());
                        sleep(PAUSE).await;
                    }
                }
            }
        });
    }
    Ok(())
}

async fn resume(root: &Path, core: &Core, file: &Path) -> io::Result<()> {
    let invalid = io::ErrorKind::InvalidData;
    let name = file.file_name().unwrap().to_str().ok_or(invalid)?;
    let mut parts = name.split('.');
    let run = Uuid::parse_str(parts.next().ok_or(invalid)?).map_err(|_| invalid)?;
    let task = Uuid::parse_str(parts.next().ok_or(invalid)?).map_err(|_| invalid)?;
    let key = Key::open(file.parent().unwrap())?;
    let body = key.read(name, &fs::read(file)?)?;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Report {
            claim: Uuid,
            #[serde(default)]
            checks: bool,
        },
        Check(Check),
    }
    let check = match serde_json::from_slice(&body)? {
        Entry::Check(check) => check,
        Entry::Report { claim, checks } => {
            let pending = Pending {
                held: Held { run, claim },
                checks,
                body,
                file: Some(file.to_owned()),
            };
            loop {
                match pending.deliver(core).await {
                    Ok(Some(check)) => break check,
                    Ok(None) => return Ok(()),
                    Err(_) => sleep(PAUSE).await,
                }
            }
        }
    };
    let root = root.to_owned();
    let folder = tokio::task::spawn_blocking(move || Folder::open(&root, task)).await??;
    check::finish(core, run, &folder, check, Some(file)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{drive::failed, protocol::Cause, test_support::TempDir};

    #[tokio::test]
    async fn a_late_acknowledgement_leaves_the_next_claim_recoverable() {
        let root = TempDir::new("late-ack");
        let task = Uuid::new_v4();
        let run = Uuid::new_v4();
        let save = async |claim, report: Report| {
            Pending::prepare(root.path(), task, Held { run, claim }, &report, false, true).await
        };
        let previous = save(
            Uuid::new_v4(),
            Report {
                limit_until: Some(123),
                ..failed(Cause::Exit)
            },
        )
        .await;
        let current = save(Uuid::new_v4(), failed(Cause::Timeout)).await;
        clear(previous.file.as_deref()).unwrap();
        let file = current.file.unwrap();
        let key = Key::open(file.parent().unwrap()).unwrap();
        let name = file.file_name().unwrap().to_str().unwrap();
        let recovered = key.read(name, &fs::read(&file).unwrap()).unwrap();
        assert_eq!(recovered, current.body);
    }
}
