//! Node-local, derived build output. Only the node writes the catalog.
mod build;
mod layer;
mod stamp;
mod storage;
pub(crate) use storage::reclaim_volume;
#[cfg(test)]
mod reuse_test;
#[cfg(test)]
mod tests;
use crate::{ActiveRunGuard, Runner, capacity, disk, drive, owner, slot};
use lina_core::goals::contract::sizing::capacity::{Pressure, Warm};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError},
    time::Duration,
};
use uuid::Uuid;

#[derive(Default, Deserialize, Serialize)]
pub struct Config {
    pub root: Option<PathBuf>,
    pub cap: Option<u64>,
}

#[derive(Clone)]
pub struct Store {
    node: PathBuf,
    root: PathBuf,
    cap: u64,
    floor: u64,
    available: fn(&Path) -> io::Result<u64>,
    wait: Duration,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Job {
    base: Warm,
    source: PathBuf,
    goal: Uuid,
}

fn hash(data: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(data))
}

fn identity(repo: &str, base: &str) -> String {
    hash(format!("{repo}\0{base}").as_bytes())
}

const WAIT: Duration = Duration::from_secs(2);
pub const WORK: &str = "/lina-work";
const CACHES: [(&str, &str); 4] = [
    ("CARGO_HOME", "cargo"),
    ("CARGO_TARGET_DIR", "target"),
    ("BUN_INSTALL_CACHE_DIR", "bun"),
    ("npm_config_cache", "npm"),
];
pub fn env() -> Vec<(String, String)> {
    CACHES
        .map(|(k, v)| (k.to_owned(), format!("/lina-cache/{v}")))
        .into()
}

impl Store {
    pub fn open(
        node: &Path,
        cli: Config,
        state: Config,
        container: Option<&slot::ContainerConfig>,
        policy: Option<capacity::Policy>,
    ) -> io::Result<Option<Self>> {
        let marker = node.join("warm-root.json");
        if let Some(raw) = disk::present(fs::read(&marker))? {
            let prior: PathBuf = serde_json::from_slice(&raw)?;
            if prior.is_absolute() {
                fs::remove_file(&marker)?;
            }
        }
        let Some(root) = cli.root.or(state.root).or_else(|| {
            std::env::var_os("LINA_NODE_WARM")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        }) else {
            return Ok(None);
        };
        let Some(cfg) = container else {
            return Ok(None);
        };
        if cfg
            .resolve_runtime()
            .is_ok_and(|rt| rt.binary.ends_with("podman"))
        {
            return Ok(None);
        }
        if !root.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        if root.parent().is_none()
            || node.starts_with(&root)
            || ["tasks", "files", "runs"]
                .iter()
                .any(|dir| root.starts_with(node.join(dir)))
            || root
                .to_str()
                .is_none_or(|p| p.contains([',', ':', '\\', '\n', '"']))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let node_id = owner::node_id_for_folder(node);
        let binding = root.join("node");
        if !binding.try_exists()? {
            if root.read_dir()?.next().is_some() {
                return Err(io::Error::other("warm root must start empty"));
            }
            owner::write_synced_atomic(&binding, node_id.as_bytes())?;
        }
        if fs::read_to_string(binding)? != node_id {
            return Err(io::Error::other("warm root belongs to another node"));
        }
        for sub in ["gen", "runs", "queue", "retry", "current"] {
            let path = root.join(sub);
            fs::create_dir_all(&path)?;
            if path.canonicalize()? != path {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        owner::write_synced_atomic(&marker, &serde_json::to_vec(&root)?)?;
        Ok(Some(Self {
            root,
            node: node.into(),
            cap: disk::bytes(cli.cap.or(state.cap).unwrap_or(60)),
            available: disk::free,
            wait: WAIT,
            floor: policy.unwrap_or_default().floor_mib.saturating_mul(1 << 20),
        }))
    }

    // Capture the remote tip before giving the worker a writable checkout.
    pub async fn enqueue(&self, work: &Path, base: (&str, &str), goal: Uuid) -> io::Result<()> {
        let (repo, branch) = base;
        let tip = format!("refs/remotes/origin/{branch}");
        let out = crate::folder::command(work)
            .args([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{tip}^{{commit}}"),
            ])
            .output()
            .await?;
        if !out.status.success() {
            return Ok(());
        }
        let commit = String::from_utf8(out.stdout)
            .map_err(io::Error::other)?
            .trim()
            .to_owned();
        let recipe = crate::folder::command(work)
            .args(["cat-file", "-e", &format!("{commit}:.lina/warm.json")])
            .output()
            .await?;
        if !recipe.status.success() {
            return Ok(());
        }
        let job = Job {
            base: Warm {
                repo: repo.into(),
                base: branch.into(),
                commit,
            },
            source: work.into(),
            goal,
        };
        owner::write_synced_atomic(
            &self.root.join("queue").join(identity(repo, branch)),
            &serde_json::to_vec(&job)?,
        )
    }

    pub async fn poll(&self, runner: &mut Runner) -> Option<(Job, slot::ContainerConfig)> {
        let mut cfg = runner.container.clone()?;
        if drive::pin_image(&mut cfg, None).await.is_err() {
            return None;
        }
        let store = self.clone();
        let image = cfg.image.clone();
        let idle = runner.held.is_empty()
            && runner.drives.values().all(|d| d.is_finished())
            && runner.building.as_ref().is_none_or(|b| b.is_finished())
            && runner.live.as_ref().is_none_or(|l| {
                l.pressure == Pressure::Ok
                    && l.avail_cpus > 0.
                    && l.avail_memory_mib >= cfg.memory_mib
            });
        let scan = tokio::task::spawn_blocking(move || store.scan(&image, idle)).await;
        let (ready, next) = match scan.map_err(io::Error::other).and_then(|r| r) {
            Ok(result) => result,
            Err(err) => {
                eprintln!("lina-node: warm catalog: {err}");
                return None;
            }
        };
        if let Some(live) = &mut runner.live {
            live.warm = ready;
            if runner.building.as_ref().is_some_and(|b| !b.is_finished()) {
                live.avail_memory_mib = live.avail_memory_mib.saturating_sub(cfg.memory_mib);
                live.avail_cpus = (live.avail_cpus - cfg.cpus).max(0.);
                live.build_runs = live.build_runs.saturating_add(1);
            }
        }
        next.map(|job| (job, cfg))
    }

    pub fn start(self, runner: &mut Runner, (job, cfg): (Job, slot::ContainerConfig)) {
        let run = Uuid::new_v4();
        let guard = ActiveRunGuard {
            run,
            claim_generation: 0,
            active_runs: Arc::clone(&runner.active_runs),
            active_assignments: Arc::clone(&runner.active_assignments),
        };
        guard
            .active_assignments
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((run, 0));
        guard
            .active_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run);
        let core = runner.core.clone();
        runner.building = Some(tokio::spawn(async move {
            if let Err(e) = self.build(job, cfg, core, run).await {
                eprintln!("lina-node: warm build: {e}");
            }
            drop(guard);
        }));
    }
}
