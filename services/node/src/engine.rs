#[path = "read_cycles.rs"]
mod read_cycles;

use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_core::goals::contract::handoff;
use lina_core::goals::contract::progress;
use lina_core::goals::contract::recovery::{Cause as Kind, classify};
use lina_core::goals::contract::run_result::RunResult;
use lina_core::wire::frame::{Call, CodeKernel, CommandEnv, Open, Outcome, Verdict, When};
use lina_core::wire::pump::{Report as Frame, WORKER_PATH, runtime_env};
use lina_core::wire::session::{End, Event};
use lina_core::wire::worker::{Folders, Journal, Start, Worker};
use reqwest::StatusCode;
use rustix::process::Pid;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time;
use uuid::Uuid;

use super::{Gate, LIMIT_WAIT_SECS, RunDirs, allowed_target, failed, reported};
use crate::PAUSE;
use crate::activity::{Ended, Outbox, Reducer, Stamp};
use crate::answers;
use crate::folder::{Dir, Folder, Prepared};
use crate::mac_slot::{AccountSpec, MacAccountSlot, append_git_safe_directories};
use crate::outbound;
use crate::owner::Ledger;
use crate::preview;
use crate::protocol::{CallError, Cause, Core, Given, Held, Leak, Posted, Report};
use crate::reclaim::capture_process_identity;
use crate::runtimes::{self, Runtimes};
use crate::slot::{self, SlotContainer, SlotMount, SlotSpec};
use crate::upkeep::AssignedGpu;
use crate::{secrets, skills};

fn verdict(server: Option<&str>) -> Verdict {
    match server {
        None => Verdict::Allow,
        Some(_) => Verdict::Block {
            reason: "This server is not in the worker package.".into(),
        },
    }
}

/// The limits of a run's code kernels, for a slot of this much memory. A kernel gets half of it, so one kernel that
/// asks for too much fails on its own before the slot's limit ends the whole run; two full ones can still reach that
/// limit. Processor time bounds a program that keeps running unseen; a cell's own time limit ends the usual long one
/// (docs/core/engine.md#code-kernel). Bun does not start under a limit much below 512 MiB.
fn code_kernel(slot_mib: u64) -> CodeKernel {
    CodeKernel {
        memory_mib: (slot_mib / 2).max(512),
        cpu_seconds: 4 * 60 * 60,
        detach_ms: 30_000,
    }
}

fn now() -> Stamp {
    Stamp {
        at: Instant::now(),
        unix: chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).timestamp(),
    }
}

pub(super) struct Session {
    worker: Worker,
    slot: Option<SlotContainer>,
    mac_slot: Option<MacAccountSlot>,
    pub updates: Updates,
    progress: Progress,
    /// The pages the run's signed-in browser goes to.
    pages: Option<mpsc::UnboundedReceiver<String>>,
}

/// The run's `PROGRESS.md` and what the activity last carried of it (lina#165).
struct Progress {
    task: Dir,
    work: PathBuf,
    warm: bool,
    sent: Option<Sent>,
}

impl Progress {
    fn new(folder: &Folder, warm: bool) -> io::Result<Self> {
        Ok(Self {
            task: folder.task().at("")?,
            work: slot::absolute_mount_path(&folder.work),
            warm,
            sent: None,
        })
    }

    /// The file as it is now, or `None` when there is none to send.
    fn read(&self) -> Option<Sent> {
        let work = self.task.folder("work").ok()??;
        let file = work.written(progress::FILE).ok()??;
        let mut text = Vec::new();
        file.take(progress::LIMIT as u64 + 1)
            .read_to_end(&mut text)
            .ok()?;
        Some(if text.len() > progress::LIMIT {
            Sent::Over
        } else {
            Sent::Whole(text)
        })
    }
}

/// A later run starts from what the core holds, so the core holds the whole file or, past the limit, the notice that
/// it holds none: never a start of it, which would hide the last step, and never an older version.
#[derive(PartialEq)]
enum Sent {
    Whole(Vec<u8>),
    Over,
}

pub(super) struct Updates {
    pub(super) step_skills: Option<Vec<String>>,
    pub(super) before: Option<std::collections::BTreeSet<String>>,
    reducer: Reducer,
    outbox: Outbox,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    #[error("the run's claim expired")]
    Stale,
    #[error(transparent)]
    Core(#[from] CallError),
    #[error(transparent)]
    Local(#[from] io::Error),
    #[error("engine ended without a settled turn: {0}")]
    Engine(&'static str),
}

async fn record(core: &Core, held: Held, journal: &mut Journal) -> Result<(), Failure> {
    while let Some(request) = journal.pending() {
        match core.usage(held, request).await {
            Ok(()) => journal.recorded(request.request_id)?,
            Err(CallError::Status(StatusCode::CONFLICT)) => return Err(Failure::Stale),
            Err(e) if e.away() => time::sleep(PAUSE).await,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Reports the usage that an earlier claim of the run left unacknowledged in its journal.
pub(super) async fn recover_usage(core: &Core, folder: &Folder, held: Held) -> io::Result<()> {
    let mut journal = Journal::recover_usage(&folder.journals().path()?, held.run)?;
    record(core, held, &mut journal)
        .await
        .map_err(io::Error::other)
}

impl Session {
    pub async fn start(
        core: &Core,
        dirs: RunDirs<'_>,
        given: &mut Given,
        gpu: Option<AssignedGpu>,
        program: &Path,
        prepared: &Prepared,
        port: Option<&preview::Port>,
    ) -> io::Result<Self> {
        let folder = dirs.folder;
        let build = given
            .pinned
            .as_ref()
            .and_then(|r| r.engine.clone())
            .ok_or_else(|| io::Error::other("no accepted engine build"))?;
        let reducer = Reducer::for_run(given, dirs.wall.into_std());
        let package = given
            .worker
            .take()
            .ok_or_else(|| io::Error::other("missing worker package"))?;
        let mut config = given
            .engine
            .take()
            .ok_or_else(|| io::Error::other("missing worker models"))?;
        let held = Held {
            run: given.run,
            claim: given.claim,
        };
        let start = if config.resume {
            if !prepared.continued {
                return Err(io::Error::other("the previous work folder is missing"));
            }
            recover_usage(core, folder, held).await?;
            Start::Resume
        } else {
            Start::First(&prepared.brief)
        };
        for model in &mut config.models {
            model.base_url = core.model_url(held.run);
            model.api_key = Some(held.claim.to_string());
        }
        let mut env = CommandEnv::default();
        for secret in &given.secrets {
            let value = std::str::from_utf8(&secret.value)
                .map_err(|_| io::Error::other("a worker variable is not UTF-8"))?;
            env.0.insert(secret.env.clone(), value.to_owned());
        }
        let kit = (!package.kit.skills.is_empty()).then(|| {
            folder
                .root
                .join(format!("{}{}", skills::KIT, package.kit.version))
        });
        let warm = dirs.volume.is_some();
        let checkout = prepared.checkout.is_some().then_some(dirs.node_root);
        let mut system_prompt = if warm {
            skills::worker_prompt_at(
                &folder.work,
                checkout,
                &package,
                Some(Path::new(crate::warm::WORK)),
            )?
        } else {
            skills::worker_prompt(&folder.work, checkout, &package)?
        };
        if config.resume {
            system_prompt.push_str(&format!(
                "\n\nRead the current answers file before continuing. This path replaces the one in the original brief.\nAnswers file: {}",
                prepared.answers_path.display()
            ));
        }
        let open = Open {
            system_prompt,
            subagent_prompt: None,
            tools: package.tools,
            agents: package.agents,
            edit: package.edit,
            // A run is one long turn, which the core cannot compact between turns (docs/core/engine.md#compaction).
            compaction: true,
            worker_activity: true,
            worker_commands: given.supports_command_until,
            browser: dirs.browser.as_ref().map(|host| host.address.clone()),
            request_ids: true,
            async_jobs: false,
            code_kernel: dirs.container.map(|container| {
                let reserved = given.reservation.map(|size| size.limit_mib);
                code_kernel(reserved.unwrap_or(container.memory_mib))
            }),
            takes_over: false,
            models: config.models,
            model: config.model,
            effort: config.effort,
            subagents: config.subagents,
            session: held.run.to_string(),
            mcp_servers: Vec::new(),
            tool_limit: config.tool_limit,
            round_limit: Some(lina_core::goals::contract::ROUND_LIMIT),
            result_max: lina_core::RESULT_MAX,
            env,
            write: given.write.clone(),
        };
        let (worker, slot, mac_slot) = if let Some(container_cfg) = dirs.container {
            let task_root = slot::absolute_mount_path(&folder.root);
            let task_work = slot::absolute_mount_path(&folder.work);
            let run_tmp = slot::absolute_mount_path(&dirs.temp.tmp);
            let run_dir = task_root.join(given.run.to_string());
            let engine_home = run_dir.join("home");
            if !run_dir.exists() {
                fs::DirBuilder::new().mode(0o700).create(&run_dir)?;
            }
            if !engine_home.exists() {
                fs::create_dir(&engine_home)?;
            }
            let allowed = given
                .write
                .as_deref()
                .map(Path::new)
                .map(allowed_target)
                .transpose()?;
            let (cmd_bin, bin_mount) = slot::container_binary(program);
            let mut mounts = vec![
                SlotMount {
                    source: task_work.clone(),
                    target: task_work.clone(),
                    readonly: false,
                },
                SlotMount {
                    source: engine_home.clone(),
                    target: engine_home.clone(),
                    readonly: false,
                },
                SlotMount {
                    source: run_tmp.clone(),
                    target: run_tmp.clone(),
                    readonly: false,
                },
            ];
            if let Some(path) = kit {
                let source = slot::absolute_mount_path(&path);
                mounts.push(SlotMount {
                    target: source.clone(),
                    source,
                    readonly: true,
                });
            }
            let [_, files] = folder.shared();
            fs::create_dir_all(&files)?;
            let files = slot::absolute_mount_path(&files);
            mounts.push(SlotMount {
                source: files.clone(),
                target: files,
                readonly: true,
            });
            if let Some(fetch_server) = dirs.fetch {
                mounts.push(fetch_server.container_mount());
            }
            if let Some(sock_mount) = dirs.outbound.container_socket_mount() {
                mounts.push(sock_mount);
            }
            mounts.push(dirs.outbound.container_ca_mount());
            if let Some(allowed) = allowed {
                let allowed = slot::absolute_mount_path(&allowed);
                mounts.push(SlotMount {
                    source: allowed.clone(),
                    target: allowed,
                    readonly: false,
                });
            }
            if let Some(m) = bin_mount {
                mounts.push(m);
            }
            if let Some(m) = slot::node_binary_mount() {
                mounts.push(m);
            }
            mounts.push(answers::mount(&dirs.temp.root));
            let natives = engine_home.join("natives");
            let mut container_env = vec![(
                "HOME".to_owned(),
                engine_home.to_string_lossy().into_owned(),
            )];
            container_env.extend(runtime_env(&engine_home, &natives).map(owned_var));
            container_env.extend([
                ("TMPDIR".to_owned(), run_tmp.to_string_lossy().into_owned()),
                ("TEMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
                ("TMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
            ]);
            for (k, v) in preview::variables(port, given.run) {
                container_env.push((k.to_owned(), v));
            }
            for (k, v) in dirs.outbound.container_env() {
                container_env.push((k.to_owned(), v));
            }
            if let Some(fetch_server) = dirs.fetch {
                container_env.push(fetch_server.container_socket_env());
            }
            let container_gpu = gpu.and_then(AssignedGpu::container_slot_gpu);
            container_env.extend(slot::container_gpu_env(container_gpu.as_ref()));
            let mut secret_env = Vec::new();
            if let Some(fetch_server) = dirs.fetch {
                secret_env.push(fetch_server.container_token_env());
            }
            let argv = crate::measure::wrap(dirs.samples, vec![cmd_bin, "lina".to_owned()]);
            let command = outbound::bridge_command(argv);
            let task_work = dirs.workdir(task_work, &mut mounts, &mut container_env);
            let spec = SlotSpec {
                reservation: given.reservation,
                name: slot::container_name_for_gen(given.run, given.claim_generation),
                image: container_cfg.image.clone(),
                memory_mib: container_cfg.memory_mib,
                cpus: container_cfg.cpus,
                workdir: task_work,
                mounts,
                env: container_env,
                secret_env,
                gpu: container_gpu,
                user: Some(slot::current_uid_gid()),
                command,
            };
            let node_root = dirs.node_root.to_path_buf();
            let cfg = container_cfg.clone();
            let owner = dirs.owner.clone();
            let volume = dirs.volume;
            let slot = tokio::task::spawn_blocking(move || {
                SlotContainer::create_with_cache(&node_root, &cfg, &owner, &spec, volume.as_deref())
            })
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
            let worker = Worker::start_contained(
                &slot.runtime().binary,
                slot.start_args(),
                build,
                Folders {
                    task: &task_root,
                    journals: &folder.journals().path()?,
                },
                open,
                start,
            )?;
            (worker, Some(slot), None)
        } else if let Some(mac_cfg) = dirs.mac_account {
            let node_root = dirs.node_root.to_path_buf();
            let cfg = mac_cfg.clone();
            let owner = dirs.owner.clone();
            let task_work = slot::absolute_mount_path(&folder.work);
            let run_tmp = slot::absolute_mount_path(&dirs.temp.tmp);
            let allowed = given
                .write
                .as_deref()
                .map(Path::new)
                .map(allowed_target)
                .transpose()?
                .map(|p| slot::absolute_mount_path(&p));
            let work_for_grant = task_work.clone();
            let tmp_for_grant = run_tmp.clone();
            let allowed_for_grant = allowed.clone();
            let answers_for_grant = answers::dir(&dirs.temp.root);
            let ca_for_grant = dirs.outbound.ca_path().to_path_buf();
            let mut installed = Runtimes::installed(&runtimes::private(folder));
            let bin = dirs.temp.bin.clone();
            let (mac_slot, path) = tokio::task::spawn_blocking(move || -> Result<_, io::Error> {
                let slot =
                    MacAccountSlot::create(&node_root, &cfg, &owner).map_err(io::Error::other)?;
                let mut grant_paths: Vec<&Path> =
                    vec![work_for_grant.as_path(), tmp_for_grant.as_path()];
                if let Some(ref extra) = allowed_for_grant {
                    grant_paths.push(extra.as_path());
                }
                slot.grant_dirs(&grant_paths).map_err(io::Error::other)?;
                slot.grant_read(&answers_for_grant)
                    .map_err(io::Error::other)?;
                slot.grant_read(&ca_for_grant).map_err(io::Error::other)?;
                // The run's account reads nothing more of the node user's files than it already can.
                installed.retain(|files| slot.can_use(&tmp_for_grant, files));
                if installed.is_empty() {
                    return Ok((slot, None));
                }
                installed.link(&bin)?;
                slot.grant_read(&bin).map_err(io::Error::other)?;
                Ok((slot, Some(runtimes::path_with(&bin)?)))
            })
            .await
            .map_err(io::Error::other)??;
            let run_home = mac_slot.home().to_path_buf();
            let mut safe_dirs: Vec<&Path> = vec![folder.work.as_path(), task_work.as_path()];
            if let Some(ref extra) = allowed {
                safe_dirs.push(extra.as_path());
            }
            let mut account_env =
                mac_account_env(&run_home, &run_tmp, given.gpu, port, given.run, &safe_dirs);
            if let Some(path) = path {
                account_env.push(("PATH".to_owned(), path.to_string_lossy().into_owned()));
            }
            for (k, v) in dirs.outbound.host_env() {
                account_env.push((k.to_owned(), v));
            }
            let outbound_port = dirs.outbound.proxy_port().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "macOS account slot outbound gate has no loopback port",
                )
            })?;
            if matches!(
                mac_slot.backend(),
                crate::mac_slot::AccountBackend::NativeMacos
            ) && !Path::new("/usr/bin/sandbox-exec").is_file()
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "macOS account slot outbound gate requires /usr/bin/sandbox-exec",
                ));
            }
            let spec = AccountSpec {
                workdir: task_work,
                env: account_env,
                secret_env: Vec::new(),
                command: vec![
                    slot::absolute_mount_path(program)
                        .to_string_lossy()
                        .into_owned(),
                    "lina".to_owned(),
                ],
                outbound_port: Some(outbound_port),
            };
            let (launch_bin, launch_args) = mac_slot.engine_launch(&spec);
            let worker = Worker::start_contained(
                &launch_bin,
                launch_args,
                build,
                Folders {
                    task: &folder.root,
                    journals: &folder.journals().path()?,
                },
                open,
                start,
            )?;
            (worker, None, Some(mac_slot))
        } else {
            let outbound_port = dirs.outbound.proxy_port().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "whole-device outbound gate has no loopback port",
                )
            })?;
            let mut variables = preview::variables(port, given.run);
            let shims = dirs
                .temp
                .install_oci_shims(&dirs.ledger.endpoint(), dirs.ledger.token())?;
            let installed = Runtimes::installed(&runtimes::private(folder));
            if !installed.is_empty() {
                installed.link(&dirs.temp.bin)?;
            }
            if shims || !installed.is_empty() {
                let path = runtimes::path_with(&dirs.temp.bin)?;
                variables.push(("PATH", path.to_string_lossy().into_owned()));
            }
            if let Some(tmp) = dirs.temp.tmp.to_str() {
                variables.push(("TEMP", tmp.to_owned()));
                variables.push(("TMP", tmp.to_owned()));
            }
            if let Some(gpu) = gpu {
                variables.extend(gpu.env_vars());
            }
            variables.extend(dirs.outbound.host_env());
            let mut ports = vec![outbound_port, dirs.ledger.port()];
            if let Some(host) = &dirs.browser {
                // The gate refuses loopback. Only this one address goes past it.
                let direct = format!("127.0.0.1:{}", host.port);
                variables.extend([("NO_PROXY", direct.clone()), ("no_proxy", direct)]);
                ports.push(host.port);
            }
            let worker = Worker::start_with_outbound(
                program,
                Folders {
                    task: &folder.root,
                    journals: &folder.journals().path()?,
                },
                open,
                start,
                variables,
                Some(&dirs.temp.tmp),
                lina_core::wire::worker::Access {
                    expected_build: Some(build),
                    ports,
                    readable: kit
                        .into_iter()
                        .chain(folder.shared().into_iter().skip(1).filter(|p| p.is_dir()))
                        .chain(installed.readable())
                        .collect(),
                },
            )?;
            if let Some(pid) = worker.handle.pid().and_then(|id| i32::try_from(id).ok()) {
                let recorded = capture_process_identity(pid)
                    .map_err(io::Error::other)
                    .and_then(|identity| {
                        Ledger::in_folder(dirs.node_root)
                            .record_process(format!("pid:{pid}"), dirs.owner, identity)
                            .map_err(io::Error::other)
                    });
                if let Err(err) = recorded {
                    worker.handle.stop();
                    return Err(err);
                }
            }
            (worker, None, None)
        };
        Ok(Self {
            worker,
            slot,
            mac_slot,
            updates: Updates {
                step_skills: package.verify_steps.then(|| {
                    package
                        .kit
                        .skills
                        .iter()
                        .filter(|s| lina_core::skills::GATED.contains(&s.name.as_str()))
                        .map(|s| s.name.clone())
                        .collect()
                }),
                before: Default::default(),
                reducer,
                outbox: Outbox::default(),
            },
            progress: Progress::new(folder, warm)?,
            pages: dirs.browser.and_then(|host| host.pages.take()),
        })
    }

    pub fn group(&self) -> Option<Pid> {
        self.worker
            .handle
            .pid()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
    }

    pub fn container_info(&self) -> Option<(PathBuf, String)> {
        self.slot
            .as_ref()
            .map(|s| (s.runtime().binary.clone(), s.name().to_owned()))
    }

    pub async fn remove_slot(&self) {
        super::remove_slot(self.slot.as_ref(), self.mac_slot.as_ref()).await;
    }

    /// What the engine sends while it stops still counts: a request it breaks off reports its usage, which goes to
    /// the activity here and to the journal in `Worker::next`, for [`Session::flush`] to post.
    pub async fn stop(&mut self) {
        self.worker.handle.stop();
        while let Ok(Frame::Event(event)) = self.worker.next().await {
            self.updates.reducer.event(&event, now());
        }
        self.remove_slot().await;
    }

    /// Posts the usage receipts the journal still holds, while the claim holds the run.
    pub async fn flush(&mut self, gate: Gate<'_>) -> Result<(), Failure> {
        record(gate.core, gate.held, &mut self.worker.journal).await
    }

    /// Sends the progress file with the run's activity whenever a step left it changed, so a later run of the task on
    /// any node starts from it.
    fn send_progress(&mut self) -> bool {
        let Some(sent) = self.progress.read() else {
            return false;
        };
        if self.progress.sent.as_ref() == Some(&sent) {
            return false;
        }
        match &sent {
            Sent::Whole(text) => self
                .updates
                .reducer
                .progress(&String::from_utf8_lossy(text), now()),
            Sent::Over => {
                self.updates.reducer.progress(progress::OVER, now());
                self.worker.handle.say(progress::TOO_LONG, When::Now, None);
            }
        }
        self.progress.sent = Some(sent);
        true
    }

    async fn read(&self, gate: Gate<'_>, call: Call) -> Result<(), Failure> {
        let handle = &self.worker.handle;
        // The core may keep the arguments (an act's content) or send them on (a search's query), so no value leaves.
        let args = secrets::masked_value(gate.secrets, Value::Object(call.arguments));
        let (answer, failed) = match call.tool.as_str() {
            "lina_recall" | "lina_open" => (
                gate.core.worker_read(gate.held, &call.tool, &args).await,
                "The worker read failed.",
            ),
            "lina_act" => (
                gate.core.worker_act(gate.held, &args).await,
                "The core did not answer, so the act may or may not be recorded. Do not do it.",
            ),
            _ => {
                handle.tool_result(call.id, "Unknown worker tool.", true, None);
                return Ok(());
            }
        };
        match answer {
            Ok(value) => {
                let text = secrets::masked(gate.secrets, &value.to_string());
                handle.tool_result(call.id, text, false, None);
            }
            Err(CallError::Status(StatusCode::CONFLICT)) => {
                handle.tool_result(call.id, "The run's claim expired.", true, None);
                return Err(Failure::Stale);
            }
            Err(CallError::Status(StatusCode::BAD_REQUEST)) if call.tool == "lina_act" => {
                let wrong = "Pass call begin with kind, summary and content, or call end with key, result and ok.";
                handle.tool_result(call.id, wrong, true, None);
            }
            Err(_) => handle.tool_result(call.id, failed, true, None),
        }
        Ok(())
    }

    pub async fn run(
        &mut self,
        gate: Gate<'_>,
        mut notes: tokio::sync::mpsc::UnboundedReceiver<crate::protocol::Noted>,
    ) -> Result<Report, Failure> {
        let mut settled = None;
        let mut cycles = read_cycles::Cycles::new(self.progress.warm);
        let mut pages = self.pages.take();
        loop {
            let due = self.updates.outbox.due(&self.updates.reducer);
            if self.updates.reducer.full() || due.is_some_and(|at| at <= Instant::now()) {
                self.updates.post(gate).await?;
                continue;
            }
            let frame = tokio::select! {
                biased;
                frame = self.worker.next() => frame?,
                Some(note) = notes.recv(), if settled.is_none() => {
                    if let Some(id) = note.note_id {
                        cycles = read_cycles::Cycles::new(self.progress.warm);
                        self.worker.note(id, note.words)?;
                    }
                    continue;
                }
                Some(page) = async { pages.as_mut()?.recv().await } => {
                    self.updates.reducer.page(&page, now());
                    continue;
                }
                () = async { if let Some(at) = due { time::sleep_until(at.into()).await; } }, if due.is_some() => continue,
            };
            let event = match frame {
                Frame::Event(event) => event,
                Frame::End(End::Closed) if settled.is_some() => break,
                Frame::End(end) => return Err(Failure::Engine(end.name())),
            };
            self.updates.reducer.event(&event, now());
            if matches!(event, Event::Line(_)) && self.send_progress() {
                cycles = read_cycles::Cycles::new(self.progress.warm);
            }
            if let Some(item) = self.updates.reducer.leaked() {
                return Ok(Report {
                    leak: Some(Leak {
                        item: item.to_owned(),
                        file: "worker output".into(),
                    }),
                    ..failed(Cause::Exit)
                });
            }
            if cycles.observe(&event, &self.progress.work, &self.updates.reducer)
                && notes.is_empty()
            {
                // Stop at the unanswered ask. A refusal would let the engine ask the model again.
                self.stop().await;
                return Ok(Report {
                    line: Some(lina_core::goals::contract::recovery::REPEATED_READ.into()),
                    ..failed(Cause::Stopped)
                });
            }
            match event {
                Event::Usage(_) => record(gate.core, gate.held, &mut self.worker.journal).await?,
                Event::ToolCall(call) => self.read(gate, call).await?,
                Event::Ask(ask) => {
                    self.worker
                        .handle
                        .verdict(ask.id, verdict(ask.server.as_deref()), None);
                }
                Event::Unasked(call) => {
                    if let Some(id) = call.id {
                        self.worker.handle.counted(id);
                    }
                }
                Event::Settled { outcome, .. } => {
                    notes.close();
                    while let Ok(note) = notes.try_recv() {
                        if let Some(id) = note.note_id {
                            self.updates.reducer.note(id, "refused", now());
                        }
                    }
                    settled = Some(outcome);
                }
                _ => {}
            }
        }
        // A page the last call went to can still wait here.
        while let Some(Ok(page)) = pages.as_mut().map(mpsc::UnboundedReceiver::try_recv) {
            self.updates.reducer.page(&page, now());
        }
        Ok(ending(settled, SystemTime::now()))
    }
}

/// The end report of a settled turn. A failure is classified before a limit is waited out, so a refused credential is
/// never waited for, even when it came as a `429` (lina#70).
fn ending(settled: Option<Outcome>, now: SystemTime) -> Report {
    let mut report = failed(Cause::Exit);
    let (status, message, limited) = match settled {
        Some(Outcome::Completed) => {
            report.exit_code = Some(0);
            return report;
        }
        Some(Outcome::RoundLimit) => return failed(Cause::RoundLimit),
        Some(Outcome::Stopped) => return failed(Cause::Stopped),
        Some(Outcome::RateLimited {
            message,
            retry_after,
            model_call,
        }) => (Some(429), message, model_call.then_some(retry_after)),
        Some(Outcome::Failed(failure)) => (failure.status, failure.message, None),
        None => (None, String::new(), None),
    };
    match (classify(status, &message), limited) {
        (Kind::Limit, Some(retry_after)) => {
            let wait = retry_after.unwrap_or(Duration::from_secs(LIMIT_WAIT_SECS as u64));
            let at = now
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .saturating_add(wait);
            report.limit_until = Some(i64::try_from(at.as_secs()).unwrap_or(i64::MAX));
        }
        (kind, _) => {
            report.exit_code = Some(1);
            report.cause = reported(kind);
        }
    }
    report
}

impl Updates {
    async fn post(&mut self, gate: Gate<'_>) -> Result<(), Failure> {
        self.outbox.fill(&mut self.reducer, now());
        while !self.outbox.batch().is_empty() {
            match self.outbox.send(gate.core, gate.held).await {
                Ok(Posted::Taken) => {}
                Ok(Posted::Stale) => return Err(Failure::Stale),
                Err(e) if e.away() => time::sleep(PAUSE).await,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub async fn finish(
        &mut self,
        gate: Gate<'_>,
        branch: Option<String>,
        report: &Report,
        files: Vec<String>,
    ) -> Result<(), Failure> {
        if report.limit_until.is_some() {
            self.reducer.pause(now());
        } else {
            let pictures = files
                .iter()
                .filter(|name| {
                    let extension = Path::new(name)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or_default();
                    matches!(
                        extension.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp" | "gif" | "heic"
                    )
                })
                .cloned()
                .collect();
            let numbers = report
                .result
                .as_deref()
                .and_then(RunResult::parse)
                .map(|r| handoff::figures(&r.proof))
                .unwrap_or_default();
            self.reducer.close(
                Ended {
                    branch,
                    files,
                    pictures,
                    numbers,
                    pull_request: None,
                },
                now(),
            );
        }
        loop {
            self.post(gate).await?;
            if self.reducer.done() {
                return Ok(());
            }
        }
    }
}

fn owned_var((name, value): (&str, &Path)) -> (String, String) {
    (name.to_owned(), value.to_string_lossy().into_owned())
}

fn mac_account_env(
    run_home: &Path,
    run_tmp: &Path,
    gpu: Option<u32>,
    port: Option<&preview::Port>,
    run: Uuid,
    safe_dirs: &[&Path],
) -> Vec<(String, String)> {
    let (engine_home, natives) = (run_tmp.join("engine"), run_home.join("natives"));
    let mut account_env = vec![("HOME".to_owned(), run_home.to_string_lossy().into_owned())];
    account_env.extend(runtime_env(&engine_home, &natives).map(owned_var));
    account_env.extend([
        ("TMPDIR".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ("TEMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ("TMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ("PATH".to_owned(), WORKER_PATH.to_owned()),
    ]);
    for (k, v) in preview::variables(port, run) {
        account_env.push((k.to_owned(), v));
    }
    if let Some(gpu) = gpu {
        account_env.push(("CUDA_DEVICE_ORDER".to_owned(), "PCI_BUS_ID".to_owned()));
        account_env.push(("CUDA_VISIBLE_DEVICES".to_owned(), gpu.to_string()));
    }
    append_git_safe_directories(&mut account_env, safe_dirs);
    account_env
}

#[cfg(test)]
#[path = "warm/engine_test.rs"]
mod warm_engine;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use lina_core::wire::frame::Failed;

    #[test]
    fn the_progress_file_is_read_only_in_the_runs_own_task_folder() {
        for whole in [false, true] {
            let temp = TempDir::new("progress-swapped");
            let folder = Folder::open(temp.path(), uuid::Uuid::new_v4()).unwrap();
            let other = temp.path().join("other");
            for (root, whose) in [(&folder.root, "own"), (&other, "another task's")] {
                fs::create_dir_all(root.join("work")).unwrap();
                fs::write(root.join("work").join(progress::FILE), whose).unwrap();
            }
            let progress = Progress::new(&folder, false).unwrap();
            let read = || match progress.read() {
                Some(Sent::Whole(text)) => Some(String::from_utf8(text).unwrap()),
                _ => None,
            };
            assert_eq!(read().as_deref(), Some("own"), "set-up");
            let (at, to) = if whole {
                (&folder.root, other)
            } else {
                (&folder.work, other.join("work"))
            };
            fs::rename(at, temp.path().join("aside")).unwrap();
            std::os::unix::fs::symlink(to, at).unwrap();
            // A task folder that was moved is still the run's own; a link at work/ is no folder of it.
            let own = whole.then_some("own");
            assert_eq!(
                read().as_deref(),
                own,
                "whole {whole}: the node read where the link leads"
            );
        }
    }

    #[test]
    fn a_refused_credential_is_reported_as_authentication_and_never_waited_out() {
        let now = UNIX_EPOCH + Duration::from_secs(1_796_256_000);
        let limited = |message: &str| Outcome::RateLimited {
            message: message.into(),
            retry_after: Some(Duration::from_secs(60)),
            model_call: true,
        };
        let refused = |status, message: &str| {
            Outcome::Failed(Failed {
                message: message.into(),
                status,
                retry_after: Some(Duration::from_secs(60)),
                model_call: true,
                images: false,
            })
        };
        for outcome in [
            limited("429 invalid_api_key"),
            limited("authentication failed, too many requests"),
            refused(Some(401), "429 Too Many Requests"),
            refused(
                Some(502),
                "502 authentication failed: the gateway refused the core's credential",
            ),
        ] {
            let report = ending(Some(outcome.clone()), now);
            assert_eq!(
                (report.cause, report.limit_until, report.exit_code),
                (Cause::Authentication, None, Some(1)),
                "{outcome:?}"
            );
        }
        let report = ending(Some(limited("429 slow down")), now);
        assert_eq!(
            (report.cause, report.limit_until),
            (Cause::Exit, Some(1_796_256_060))
        );
        let report = ending(Some(refused(Some(502), "the model call failed")), now);
        assert_eq!(
            (report.cause, report.limit_until, report.exit_code),
            (Cause::Exit, None, Some(1))
        );
    }

    #[test]
    fn a_kernel_gets_half_of_its_slot_and_never_less_than_it_needs_to_start() {
        let memory = |slot| code_kernel(slot).memory_mib;
        assert_eq!((memory(8192), memory(4096), memory(512)), (4096, 2048, 512));
    }

    #[test]
    fn mac_account_env_configures_scoped_git_safe_directories() {
        let temp = TempDir::new("engine_mac_git_safe");
        let run_home = temp.path().join("home");
        let run_tmp = temp.path().join("tmp");
        let work = temp.path().join("work");
        let allowed = temp.path().join("allowed");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&allowed).unwrap();
        let abs_work = slot::absolute_mount_path(&work);
        let abs_allowed = slot::absolute_mount_path(&allowed);
        let abs_tmp = slot::absolute_mount_path(&run_tmp);

        let env = mac_account_env(
            &run_home,
            &abs_tmp,
            None,
            None,
            Uuid::new_v4(),
            &[work.as_path(), abs_work.as_path(), abs_allowed.as_path()],
        );
        assert!(env.iter().any(|(k, v)| k == "LINA_AGENT_RUNTIME_HOME"
            && v == abs_tmp.join("engine").to_string_lossy().as_ref()));
        let count: usize = env
            .iter()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .expect("GIT_CONFIG_COUNT present")
            .1
            .parse()
            .unwrap();
        let mut safe_values = Vec::new();
        for idx in 0..count {
            let key = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_KEY_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            let val = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_VALUE_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            assert_eq!(key, "safe.directory");
            assert_ne!(val, "*", "wildcard safe.directory is forbidden");
            safe_values.push(val.to_owned());
        }
        assert!(safe_values.contains(&abs_work.to_string_lossy().into_owned()));
        assert!(safe_values.contains(&abs_allowed.to_string_lossy().into_owned()));
        assert!(!safe_values.contains(&abs_tmp.to_string_lossy().into_owned()));
    }
}
