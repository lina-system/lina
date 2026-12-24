use crate::{
    PAUSE, check,
    folder::Folder,
    owner,
    protocol::{CallError, Core, Exited, Held, Report},
};
use lina_core::goals::contract::check::Reading;
use lina_core::goals::contract::{check::Request, delivery::Key};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::{fs, io};
use tokio::time::sleep;
use uuid::Uuid;

mod launch;
use launch::{Launch, Slot};

const LAUNCHES: &str = "worker-launches.json";

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Vec<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn assignment(held: Held) -> Exited {
    Exited {
        run: held.run,
        claim_hash: lina_core::goals::contract::resume::hash(held.claim.as_bytes()),
    }
}

/// Only the poll loop writes these receipts. A lost response replays the same batch.
pub struct Exits {
    path: PathBuf,
    pending: Vec<Exited>,
    unsaved: bool,
    root: PathBuf,
    launches: Vec<Launch>,
    boot: Option<Uuid>,
    slot: Slot,
}

impl Exits {
    pub fn open(
        root: &Path,
        container: Option<&crate::slot::ContainerConfig>,
        account: Option<&crate::mac_slot::MacAccountConfig>,
    ) -> io::Result<Self> {
        let path = root.join("worker-exits.json");
        let launch_path = root.join(owner::RUNS_DIR).join(LAUNCHES);
        let mut exits = Self {
            pending: load(&path)?,
            path,
            unsaved: false,
            launches: load(&launch_path)?,
            root: root.to_owned(),
            boot: launch::boot_id(),
            slot: Slot::Host,
        };
        exits.sweep_and_reconcile(root, container, account);
        exits.persist();
        Ok(exits)
    }

    pub fn launch(&mut self, held: Held) -> io::Result<()> {
        self.launches.push(Launch {
            assignment: assignment(held),
            boot: self.boot,
            slot: self.slot.clone(),
        });
        let result = self.save_launches();
        if result.is_err() {
            self.launches.pop();
        }
        result
    }

    fn save_launches(&self) -> io::Result<()> {
        // The sweep removes per-run directories, never their shared journal.
        let runs = self.root.join(owner::RUNS_DIR);
        let path = runs.join(LAUNCHES);
        if self.launches.is_empty() {
            if runs.try_exists()? {
                clear(Some(&path))?;
            }
            return Ok(());
        }
        fs::create_dir_all(&runs)?;
        fs::File::open(&self.root)?.sync_all()?;
        owner::write_synced_atomic(&path, &serde_json::to_vec(&self.launches)?)
    }

    pub fn record(&mut self, held: Held) {
        self.pending.push(assignment(held));
        self.unsaved = true;
        self.persist();
    }

    fn persist(&mut self) {
        if self.unsaved {
            match serde_json::to_vec(&self.pending)
                .map_err(io::Error::from)
                .and_then(|bytes| owner::write_synced_atomic(&self.path, &bytes))
            {
                Ok(()) => self.unsaved = false,
                Err(e) => eprintln!("lina-node: could not persist worker exit: {e}"),
            }
        }
    }

    pub fn pending(&mut self) -> &[Exited] {
        // Retry a failed save on each outbound attempt, without blocking delivery.
        self.persist();
        &self.pending
    }

    pub fn acknowledged(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            // A crash between these writes can only replay the acknowledged receipts.
            self.launches
                .retain(|launch| !launch.in_batch(&self.pending));
            self.save_launches()?;
            clear(Some(&self.path))?;
            self.pending.clear();
            self.unsaved = false;
        }
        Ok(())
    }
}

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
            let claim = lina_core::goals::contract::resume::hash(held.claim.as_bytes());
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
    /// On [`CallError::StaleEnd`] the report stays: a poll that still names the run renews its lease, and the core then
    /// takes the report. Once the run is stopped or the node restarted, nothing renews it.
    pub async fn deliver(&self, core: &Core) -> Result<Option<Check>, CallError> {
        let request = core
            .send_end(self.held, &self.body, self.checks, self.file.is_some())
            .await?;
        if let Some(request) = request {
            Ok(Some(Check {
                request,
                phase: Phase::Ready,
            }))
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
    ObservedAll(Vec<Option<Reading>>),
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

pub fn restore(root: &Path, core: &Core, target: check::Target) -> io::Result<()> {
    let dir = root.join("end-reports");
    if !dir.try_exists()? {
        return Ok(());
    }
    let files = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    for entry in files {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        retry(root, core, entry.path(), target.clone());
    }
    Ok(())
}

pub fn retry(root: &Path, core: &Core, file: PathBuf, target: check::Target) {
    let root = root.to_owned();
    let core = core.clone();
    tokio::spawn(async move {
        while let Err(e) = resume(&root, &core, &file, &target).await {
            eprintln!("lina-node: could not resume end delivery: {}", e.kind());
            sleep(PAUSE).await;
        }
    });
}

async fn resume(root: &Path, core: &Core, file: &Path, target: &check::Target) -> io::Result<()> {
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
        Entry::Check(Check {
            phase: Phase::Ready,
            ..
        }) => return clear(Some(file)),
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
                    // This node holds the run no more, so no poll of it renews the lease.
                    Err(CallError::StaleEnd) => return clear(Some(file)),
                    Err(_) => sleep(PAUSE).await,
                }
            }
        }
    };
    let root = root.to_owned();
    let folder = tokio::task::spawn_blocking(move || Folder::open(&root, task)).await??;
    check::finish(core, run, &folder, check, Some(file), target).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{drive::failed, protocol::Cause, test_support::TempDir};

    #[tokio::test]
    async fn a_restart_skips_a_check_the_core_has_cancelled() {
        use axum::{
            Json, Router,
            http::{StatusCode, Uri},
            response::IntoResponse,
        };
        use lina_core::goals::contract::delivery::{DIGEST, OUTCOME};
        let root = TempDir::new("cancelled-check");
        let task = Uuid::new_v4();
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let work = Folder::open(root.path(), task).unwrap().work.clone();
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("Makefile"), "test:\n\t@touch ran\n").unwrap();
        let pending =
            Pending::prepare(root.path(), task, held, &failed(Cause::Exit), true, true).await;
        let digest = lina_core::goals::contract::resume::hash(&pending.body);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "test".into(),
        )
        .unwrap();
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let app = Router::new().fallback(move |uri: Uri| {
            let first = !seen.swap(true, std::sync::atomic::Ordering::SeqCst);
            tx.send(uri.path().to_owned()).unwrap();
            let digest = digest.clone();
            async move {
                let headers = [(DIGEST, digest.as_str()), (OUTCOME, "recorded")];
                if first {
                    let spec =
                        r#"{"command":{"argv":["make","test"],"timeout_secs":10,"stdout":"ok"}}"#
                            .to_owned();
                    let request = Request {
                        check_id: Uuid::new_v4(),
                        deadline: i64::MAX,
                        fingerprint: lina_core::goals::contract::check::fingerprint(&spec),
                        spec,
                        head: None,
                    };
                    (headers, Json(request)).into_response()
                } else {
                    (StatusCode::NO_CONTENT, headers).into_response()
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(pending.deliver(&core).await.unwrap().is_some());
        let file = pending.file.unwrap();
        resume(root.path(), &core, &file, &check::Target::Host)
            .await
            .unwrap();
        server.abort();
        assert!(!work.join("ran").exists());
        assert!(!file.exists());
        assert_eq!(requests.try_recv().unwrap(), requests.try_recv().unwrap());
    }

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
