use super::{stamp::Sources, *};
use crate::folder::command;
use crate::{
    Core,
    outbound::{self, OutboundGate},
    owner::Owner,
    protocol::Held,
    slot::{SlotContainer, SlotMount, SlotSpec},
};
use std::{process::Stdio, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    version: u32,
    commands: Vec<Vec<String>>,
}

impl Recipe {
    fn parse(raw: &[u8]) -> io::Result<Self> {
        let recipe: Self = serde_json::from_slice(raw)?;
        if recipe.version != 1
            || recipe.commands.is_empty()
            || recipe
                .commands
                .iter()
                .any(|cmd| cmd.first().is_none_or(|arg| arg.is_empty()))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(recipe)
    }
}

impl Store {
    pub(super) async fn build(
        &self,
        job: Job,
        cfg: slot::ContainerConfig,
        core: Arc<Core>,
        run: Uuid,
    ) -> io::Result<()> {
        let id = identity(&job.base.repo, &job.base.base);
        let owner = Owner::for_run(run, Some(job.goal), Duration::from_secs(7200))
            .map_err(io::Error::other)?
            .with_node(owner::node_id_for_folder(&self.node));
        let store = self.clone();
        let rt = cfg.resolve_runtime().map_err(io::Error::other)?;
        let image = cfg.image.clone();
        let (dir, owner) = tokio::task::spawn_blocking(move || {
            store.reserve(&owner, &rt, &image, None).map(|d| (d, owner))
        })
        .await
        .map_err(io::Error::other)??;
        // Until a clean failure records its actual end, cover the full
        // possible build lifetime plus the retry delay across a node kill.
        self.defer(&id, slot::unix_now().saturating_add(3600))?;
        let result = tokio::time::timeout(Duration::from_secs(3600), async {
            let work = dir.join("source");
            let output = dir.join("output");
            // The slot entrypoint redirects an absent CARGO_HOME to its disposable home.
            for (_, dir) in CACHES {
                fs::create_dir_all(output.join("cache").join(dir))?;
            }
            let source = Seal::of(&self.node, &job.source)?;
            let copy = Seal::at(dir.join("source.partial"))?;
            // A worker could write the objects and refs there. A transfer names each object by what it holds, so a changed
            // one is missing and the build fails. Only the base commit and the tags are taken: a build script would take
            // the worker's branches for origin's. Version 2 lets a commit be asked for by its name.
            let commit = job.base.commit.as_str();
            let format = if commit.len() == 64 { "sha256" } else { "sha1" };
            let mut init = command(&copy);
            init.args(["init", "-q", &format!("--object-format={format}")]);
            let mut fetch = command(&copy);
            fetch
                .args([
                    "-c",
                    "protocol.version=2",
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                ])
                .arg(fs::canonicalize(source.dir())?)
                .args([commit, "+refs/tags/*:refs/tags/*"]);
            // A build script that names its commit watches the branch's ref, or the folder of refs while the branch is
            // packed. That folder also exists in a task's checkout and changes with its commits. A detached HEAD would
            // leave only HEAD watched, which a commit on the task's branch does not write.
            let mut checkout = command(&copy);
            // A tag can have the commit's name, and the new branch would then start at the tag. `^0` fits no ref's name.
            checkout.args(["checkout", "-B", "lina-warm", &format!("{commit}^0")]);
            let mut pack = command(&copy);
            pack.args(["pack-refs", "--all"]);
            // The fetch must succeed: with a file missing, the checkout alone leaves it out and still reports success.
            for mut git in [init, fetch, checkout, pack] {
                let out = git.kill_on_drop(true).output().await?;
                if !out.status.success() {
                    return Err(io::Error::other("base checkout failed"));
                }
            }
            // Git only warns when it takes a ref for the commit.
            if seal::sha(&copy.git_dir(), "HEAD").as_deref() != Some(commit) {
                return Err(io::Error::other("the checkout is not at the base commit"));
            }
            // A checkout leaves out a file it could not write and still succeeds.
            let missing = command(&copy)
                .args(["ls-files", "--deleted"])
                .kill_on_drop(true)
                .output()
                .await?;
            if !missing.status.success() {
                return Err(io::Error::other("listing missing files failed"));
            }
            if !missing.stdout.is_empty() {
                return Err(io::Error::other("a file of the base commit is missing"));
            }
            let dated = copy.dir().to_owned();
            let sources = tokio::task::spawn_blocking(move || Sources::record(&dated))
                .await
                .map_err(io::Error::other)??;
            // The new times must not read as changes to a build script that asks Git.
            let refreshed = command(&copy)
                .args(["update-index", "-q", "--refresh"])
                .kill_on_drop(true)
                .output()
                .await?;
            if !refreshed.status.success() {
                eprintln!("lina-node: warm build: the Git index was not refreshed");
            }
            let blob = command(&copy)
                .args(["show", &format!("{commit}:.lina/warm.json")])
                .output()
                .await?;
            // The recipe can write there, so git runs no more from here on. The move keeps the times and the index.
            copy.hand_over(&work)?;
            let recipe = Recipe::parse(&blob.stdout)?;
            let key = hash(&serde_json::to_vec(&(
                &cfg.image,
                &job.base,
                hash(&blob.stdout),
                std::env::consts::ARCH,
            ))?);
            let gate = OutboundGate::start(
                Held {
                    run,
                    claim: Uuid::nil(),
                },
                outbound::build_reads(core.base_url())?,
                core.as_ref().clone(),
                dir.join("ca.pem"),
                self.node.join(outbound::AUDIT_LOG_FILE),
                true,
            )
            .await?;
            let mut mounts = vec![
                SlotMount {
                    source: work.clone(),
                    target: WORK.into(),
                    readonly: false,
                },
                SlotMount {
                    source: output.join("cache"),
                    target: "/lina-cache".into(),
                    readonly: false,
                },
                gate.container_ca_mount(),
            ];
            mounts.extend(gate.container_socket_mount());
            mounts.extend(slot::node_binary_mount());
            let mut vars = env();
            vars.extend(gate.container_env().into_iter().map(|(k, v)| (k.into(), v)));
            vars.push((
                "CARGO_HTTP_CAINFO".into(),
                slot::OUTBOUND_CA_IN_CONTAINER.into(),
            ));
            vars.push(("HOME".into(), "/tmp".into()));
            for (i, argv) in recipe.commands.into_iter().enumerate() {
                let spec = SlotSpec {
                    reservation: None,
                    name: format!("lina-prebuild-{run}-{i}"),
                    image: cfg.image.clone(),
                    memory_mib: cfg.memory_mib,
                    cpus: cfg.cpus,
                    workdir: WORK.into(),
                    mounts: mounts.clone(),
                    env: vars.clone(),
                    secret_env: vec![],
                    gpu: None,
                    user: Some(slot::current_uid_gid()),
                    command: outbound::bridge_command(argv),
                };
                let node = self.node.clone();
                let config = cfg.clone();
                let label = owner.clone();
                let slot = tokio::task::spawn_blocking(move || {
                    SlotContainer::create(&node, &config, &label, &spec)
                })
                .await
                .map_err(io::Error::other)?
                .map_err(io::Error::other)?;
                let status = slot
                    .start_command()
                    .kill_on_drop(true)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await?;
                if !slot.remove_async().await || !status.success() {
                    return Err(io::Error::other(format!(
                        "recipe command {} failed ({status})",
                        i + 1
                    )));
                }
            }
            let store = self.clone();
            tokio::task::spawn_blocking(move || {
                sources.save(&work, &output)?;
                store.publish(&output, &job, &cfg.image, &key)
            })
            .await
            .map_err(io::Error::other)?
        })
        .await
        .map_err(io::Error::other)
        .and_then(|r| r);
        if result.is_err() {
            self.defer(&id, slot::unix_now())?;
        }
        result
    }
}
