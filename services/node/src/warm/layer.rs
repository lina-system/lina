use super::*;
use crate::owner::{ContainerOp, Ledger, ObjectSpec, Owner};

impl Store {
    pub async fn layer(
        &self,
        owner: &Owner,
        cfg: &slot::ContainerConfig,
        base: (&str, &str),
    ) -> Option<String> {
        let store = self.clone();
        let owner = owner.clone();
        let cfg = cfg.clone();
        let (repo, branch) = (base.0.to_owned(), base.1.to_owned());
        match tokio::task::spawn_blocking(move || store.mount(&owner, &cfg, (&repo, &branch)))
            .await
            .map_err(io::Error::other)
            .and_then(|r| r)
        {
            Ok(name) => Some(name),
            Err(err) => {
                eprintln!("lina-node: starting cold: {err}");
                None
            }
        }
    }

    fn mount(
        &self,
        owner: &Owner,
        cfg: &slot::ContainerConfig,
        base: (&str, &str),
    ) -> io::Result<String> {
        let rt = cfg.resolve_runtime().map_err(io::Error::other)?;
        let dir = self.reserve(owner, &rt, &cfg.image, Some(base))?;
        let key = fs::read_to_string(dir.join("pin"))?;
        let lower = self.root.join("gen").join(key).join("cache");
        let upper = dir.join("upper");
        let work = dir.join("work");
        fs::create_dir(&upper)?;
        fs::create_dir(&work)?;
        let name = format!("lina-warm-{}-{}", owner.run, Uuid::new_v4());
        let ledger = Ledger::in_folder(&self.node);
        let volume = ObjectSpec::Volume {
            name: name.clone(),
            args: vec![
                "--driver".into(),
                "local".into(),
                "--opt".into(),
                "type=overlay".into(),
                "--opt".into(),
                "device=overlay".into(),
                "--opt".into(),
                format!(
                    "o=lowerdir={},upperdir={},workdir={},index=off",
                    lower.display(),
                    upper.display(),
                    work.display()
                ),
            ],
        };
        rt.create_object(&ledger, owner, &volume)
            .map_err(io::Error::other)?;
        // Docker defers the mount until start. Probe before the actual worker
        // can have side effects so a refused overlay can safely run cold.
        let probe = ObjectSpec::Container {
            name: format!("lina-mount-{}", owner.run),
            op: ContainerOp::Run,
            args: vec![
                "--rm".into(),
                "--network=none".into(),
                "--user".into(),
                slot::current_uid_gid(),
                "--mount".into(),
                slot::cache_mount(&name),
                "--entrypoint=/bin/sh".into(),
                cfg.image.clone(),
                "-ec".into(),
                "test -w /lina-cache".into(),
            ],
        };
        rt.create_object(&ledger, owner, &probe)
            .map_err(io::Error::other)?;
        Ok(name)
    }
}
