use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use lina_core::goals::contract::resume::{
    Assignment, Failure, MAX_UNENCODED_BYTES, Pair, Restored, Save, SavedFile, allowed, hash,
    local_name,
};
use lina_core::large_files::{LARGEST, Pointer};
use lina_core::permissions::redact;
use rustix::fs::{FileType, Mode};

use crate::folder::{Dir, Folder};
use crate::protocol::{Core, Given, Held};
use crate::secrets::Search;

/// Adds the files in `dir`, which lies at `rel` in the work folder. It goes on only from opened folders, never by a path.
fn inventory(dir: &Dir, rel: &Path, paths: &mut BTreeSet<String>) -> Result<(), Failure> {
    for item in dir.names().map_err(|_| Failure::Workspace)? {
        if item == ".git" && rel.as_os_str().is_empty() {
            continue;
        }
        let path = rel.join(&item);
        let name = path
            .to_str()
            .filter(|n| allowed(n))
            .ok_or(Failure::Workspace)?;
        match dir.kind(&item).map_err(|_| Failure::Workspace)? {
            Some(FileType::Directory) => {
                let sub = dir.folder(&item).map_err(|_| Failure::Workspace)?;
                inventory(&sub.ok_or(Failure::Workspace)?, &path, paths)?
            }
            Some(FileType::RegularFile) => {
                paths.insert(name.to_owned());
            }
            Some(FileType::Symlink) if name.starts_with("large/") => {
                paths.insert(name.to_owned());
            }
            _ => return Err(Failure::Workspace),
        }
    }
    Ok(())
}

fn read(
    work: &Dir,
    name: &str,
    budget: &mut usize,
    given: &Given,
) -> Result<(Vec<u8>, bool), Failure> {
    let file = work.written(name).ok().flatten();
    read_file(file.ok_or(Failure::Workspace)?, budget, given)
}

fn read_file(f: File, budget: &mut usize, given: &Given) -> Result<(Vec<u8>, bool), Failure> {
    let m = f.metadata().map_err(|_| Failure::Workspace)?;
    if !m.is_file() || m.nlink() != 1 || m.len() > *budget as u64 {
        return Err(Failure::Workspace);
    }
    let mut data = Vec::new();
    f.take(*budget as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Failure::Workspace)?;
    if data.len() as u64 != m.len() || Search::new(&given.secrets).feed(&data).is_some() {
        return Err(Failure::Workspace);
    }
    *budget -= data.len();
    Ok((data, m.mode() & 0o111 != 0))
}

/// The pointer of a large file, from where the link in its place leads.
fn checked_pointer(folder: &Folder, target: &Path, given: &Given) -> Result<String, Failure> {
    use sha2::{Digest, Sha256};
    let bad = Failure::LargeFileMismatch;
    let digest = target.file_name().and_then(|s| s.to_str()).ok_or(bad)?;
    let sha256 = digest
        .parse::<lina_core::large_files::Sha256>()
        .map_err(|_| bad)?;
    let cache = &folder.shared()[1];
    if digest != sha256.to_string() || target != cache.join(digest) {
        return Err(bad);
    }
    let mut file = Dir::open(cache.parent().ok_or(bad)?, "files")
        .and_then(|d| d.open_file(digest))
        .map_err(|_| bad)?;
    let meta = file.metadata().map_err(|_| bad)?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o444 || meta.nlink() != 1 || meta.len() > LARGEST
    {
        return Err(bad);
    }
    let mut hash = Sha256::new();
    let mut search = Search::new(&given.secrets);
    let mut buf = vec![0u8; 65536];
    let mut size = 0;
    loop {
        let n = file.read(&mut buf).map_err(|_| bad)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > meta.len() || search.feed(&buf[..n]).is_some() {
            return Err(bad);
        }
        hash.update(&buf[..n]);
    }
    if size != meta.len() || hash.finalize()[..] != sha256.0 {
        return Err(bad);
    }
    String::from_utf8(Pointer { sha256, size }.bytes()).map_err(|_| bad)
}

async fn restore_large(
    folder: &Folder,
    pair: &Pair,
    disk: u64,
    continued: bool,
) -> Result<(), Failure> {
    let bad = Failure::LargeFileMismatch;
    let cache = &folder.shared()[1];
    let work = folder.opened_work().map_err(|_| bad)?;
    for (name, text) in &pair.large {
        let pointer = Pointer::parse(text.as_bytes()).ok_or(bad)?;
        let path = Path::new(name);
        let target = cache.join(pointer.sha256.to_string());
        if continued && work.target(path).map_err(|_| bad)?.as_ref() != Some(&target) {
            return Err(bad);
        }
        crate::fetch::restore_cache(cache.parent().ok_or(bad)?, pointer, disk)
            .await
            .map_err(|error| match error {
                crate::fetch::FetchError::Differs => bad,
                _ => Failure::LargeFileUnavailable,
            })?;
        if !continued {
            work.at(path.parent().ok_or(bad)?)
                .map_err(|_| bad)?
                .symlink(&target, path.file_name().ok_or(bad)?)
                .map_err(|_| bad)?;
        }
    }
    Ok(())
}

fn files(
    folder: &Folder,
    work: &Dir,
    given: &Given,
    budget: &mut usize,
    large: &mut BTreeMap<String, String>,
) -> Result<BTreeMap<String, SavedFile>, Failure> {
    let mut names = BTreeSet::new();
    inventory(work, Path::new(""), &mut names)?;
    for name in &names {
        if name.starts_with("large/")
            && let Some(target) = work.target(name).map_err(|_| Failure::LargeFileMismatch)?
        {
            large.insert(name.clone(), checked_pointer(folder, &target, given)?);
        }
    }
    names
        .into_iter()
        .filter(|name| !large.contains_key(name))
        .map(|name| {
            let (bytes, executable) = read(work, &name, budget, given)?;
            if let Ok(s) = std::str::from_utf8(&bytes)
                && redact::stored(s) != s
            {
                return Err(Failure::Workspace);
            }
            Ok((
                name,
                SavedFile {
                    executable,
                    size: bytes.len(),
                    sha256: hash(&bytes),
                    bytes,
                },
            ))
        })
        .collect()
}

fn journal(folder: &Folder, given: &Given, budget: &mut usize) -> Result<String, Failure> {
    let dir = folder.task().folder(given.run.to_string());
    let dir = dir.ok().flatten().ok_or(Failure::MissingJournal)?;
    if !dir.kind("session.jsonl").is_ok_and(|kind| kind.is_some()) {
        return Err(Failure::MissingJournal);
    }
    let file = dir.regular("session.jsonl").ok().flatten();
    let (bytes, _) =
        read_file(file.ok_or(Failure::Journal)?, budget, given).map_err(|_| Failure::Journal)?;
    String::from_utf8(bytes).map_err(|_| Failure::Journal)
}

fn check_local_secrets(pair: &Pair, given: &Given) -> Result<(), Failure> {
    let claim = given.claim.to_string();
    for (name, file) in &pair.local {
        for data in [name.as_bytes(), file.bytes.as_slice()] {
            if Search::new(&given.secrets).feed(data).is_some()
                || data.windows(claim.len()).any(|s| s == claim.as_bytes())
            {
                return Err(Failure::SessionFiles);
            }
        }
    }
    Ok(())
}

fn local_dir(folder: &Folder, given: &Given, account_tmp: Option<&Path>) -> Result<Dir, Failure> {
    let run = given.run.to_string();
    let home = match account_tmp {
        Some(tmp) => Dir::open(tmp, "engine"),
        None => folder.task().at(Path::new(&run).join("home")),
    };
    home.and_then(|dir| dir.at(Path::new("sessions").join(run).join("local")))
        .map_err(|_| Failure::SessionFiles)
}

fn local_files(
    dir: &Dir,
    given: &Given,
    budget: &mut usize,
) -> Result<BTreeMap<String, SavedFile>, Failure> {
    fn collect(
        dir: &Dir,
        prefix: &str,
        given: &Given,
        budget: &mut usize,
        saved: &mut BTreeMap<String, SavedFile>,
    ) -> Result<(), Failure> {
        for entry in dir.entries().map_err(|_| Failure::SessionFiles)? {
            let entry = entry.map_err(|_| Failure::SessionFiles)?;
            let leaf = entry
                .file_name()
                .to_str()
                .map_err(|_| Failure::SessionFiles)?;
            if matches!(leaf, "." | "..") {
                continue;
            }
            let name = format!("{prefix}{leaf}");
            if !local_name(&name) || Search::new(&given.secrets).feed(name.as_bytes()).is_some() {
                return Err(Failure::SessionFiles);
            }
            match entry.file_type() {
                rustix::fs::FileType::Directory => {
                    let sub = dir.open_child(leaf).map_err(|_| Failure::SessionFiles)?;
                    collect(&sub, &format!("{name}/"), given, budget, saved)?;
                }
                rustix::fs::FileType::RegularFile => {
                    let file = dir.open_file(leaf).map_err(|_| Failure::SessionFiles)?;
                    let (bytes, executable) =
                        read_file(file, budget, given).map_err(|_| Failure::SessionFiles)?;
                    saved.insert(
                        name,
                        SavedFile {
                            executable,
                            size: bytes.len(),
                            sha256: hash(&bytes),
                            bytes,
                        },
                    );
                }
                _ => return Err(Failure::SessionFiles),
            }
        }
        Ok(())
    }
    let mut saved = BTreeMap::new();
    collect(dir, "", given, budget, &mut saved)?;
    Ok(saved)
}

pub(super) async fn snapshot(
    folder: &Folder,
    given: &Given,
    account_tmp: Option<&Path>,
    before: &BTreeSet<String>,
) -> Result<Save, Failure> {
    let work = folder.opened_work().map_err(|_| Failure::Workspace)?;
    save(folder, &work, given, account_tmp, before)
}

/// Saves what the opened folder `work` holds. Its commit and files come only from there and never by its path, where
/// another folder may stand by now.
fn save(
    folder: &Folder,
    work: &Dir,
    given: &Given,
    account_tmp: Option<&Path>,
    before: &BTreeSet<String>,
) -> Result<Save, Failure> {
    let assignment = given.checkpoint.as_ref().ok_or(Failure::Snapshot)?;
    let workspace_head = if given.repo.is_some() {
        Some(Folder::revision_in(work).map_err(|_| Failure::Snapshot)?)
    } else {
        None
    };
    let mut budget = MAX_UNENCODED_BYTES;
    let journal = journal(folder, given, &mut budget)?;
    let mut large = BTreeMap::new();
    let files = files(folder, work, given, &mut budget, &mut large)?;
    let local = local_files(&local_dir(folder, given, account_tmp)?, given, &mut budget)?;
    let deleted = before
        .iter()
        .filter(|n| !files.contains_key(*n) && !large.contains_key(*n))
        .cloned()
        .collect();
    let pair = Pair {
        run: given.run,
        workspace_head,
        generation: assignment.generation,
        parent: assignment.revision,
        files,
        local,
        large,
        deleted,
        journal_size: journal.len(),
        journal_digest: hash(journal.as_bytes()),
        journal,
    };
    let save = Save {
        digest: pair.digest(),
        pair,
    };
    save.check(given.run).map_err(|_| Failure::Snapshot)?;
    check_local_secrets(&save.pair, given)?;
    Ok(save)
}

fn materialize(
    folder: &Folder,
    pair: &Pair,
    existing: &BTreeSet<String>,
    after: &[lina_core::goals::contract::run_after::AfterFile],
) -> Result<(), Failure> {
    let mut read_only = BTreeSet::new();
    for input in after {
        let name = input.path();
        if !pair
            .files
            .get(&name)
            .is_some_and(|f| f.bytes == input.content && !f.executable)
        {
            return Err(Failure::Workspace);
        }
        read_only.insert(name);
    }
    if existing
        .iter()
        .any(|n| !pair.files.contains_key(n) && !pair.deleted.contains(n))
    {
        return Err(Failure::Workspace);
    }
    let root = folder.opened_work().map_err(|_| Failure::Workspace)?;
    let mut obsolete = BTreeSet::new();
    for name in &pair.deleted {
        if !existing.contains(name) {
            continue;
        }
        let path = Path::new(name);
        let parent = path.parent().ok_or(Failure::Workspace)?;
        root.at(parent)
            .and_then(|d| d.remove_file(path.file_name().unwrap()))
            .map_err(|_| Failure::Workspace)?;
        if let Some(target) = parent
            .ancestors()
            .find(|p| p.to_str().is_some_and(|s| pair.files.contains_key(s)))
        {
            obsolete.extend(parent.ancestors().take_while(|p| p.starts_with(target)));
        }
    }
    for path in obsolete.into_iter().rev() {
        root.at(path.parent().ok_or(Failure::Workspace)?)
            .and_then(|d| d.remove_empty_dir(path.file_name().unwrap()))
            .map_err(|_| Failure::Workspace)?;
    }
    for (name, file) in &pair.files {
        if read_only.contains(name) {
            continue;
        }
        let path = Path::new(name);
        let mode = Mode::from_raw_mode(if file.executable { 0o700 } else { 0o600 });
        root.at(path.parent().ok_or(Failure::Workspace)?)
            .and_then(|d| d.write_with(path.file_name().unwrap(), &file.bytes, mode))
            .map_err(|_| Failure::Workspace)?;
    }
    let dir = folder
        .task()
        .sub(pair.run.to_string())
        .map_err(|_| Failure::Journal)?;
    dir.sub("home").map_err(|_| Failure::Workspace)?;
    dir.write_with(
        "session.jsonl",
        pair.journal.as_bytes(),
        Mode::from_raw_mode(0o600),
    )
    .map_err(|_| Failure::Journal)
}

pub(super) async fn prepare(
    core: &Core,
    folder: &Folder,
    given: &Given,
    continued: bool,
    account_tmp: Option<&Path>,
    disk: u64,
    before: &mut BTreeSet<String>,
) -> Result<(), Failure> {
    let Some(Assignment {
        restore, revision, ..
    }) = &given.checkpoint
    else {
        return if given.engine.as_ref().is_some_and(|e| e.resume) {
            Err(Failure::Confirmation)
        } else {
            Ok(())
        };
    };
    let work = folder.opened_work().map_err(|_| Failure::Workspace)?;
    inventory(&work, Path::new(""), before)?;
    let Some(save) = restore else { return Ok(()) };
    let revision = revision.ok_or(Failure::Confirmation)?;
    save.check(given.run).map_err(|_| Failure::Snapshot)?;
    let p = &save.pair;
    check_local_secrets(p, given)?;
    if let Some(head) = &p.workspace_head
        && folder.revision().map_err(|_| Failure::Workspace)? != *head
    {
        return Err(Failure::Workspace);
    }
    if !continued {
        if folder
            .root
            .join(given.run.to_string())
            .join("session.jsonl")
            .exists()
        {
            return Err(Failure::Workspace);
        }
        materialize(folder, p, before, &given.after)?;
    }
    let mut budget = MAX_UNENCODED_BYTES;
    if journal(folder, given, &mut budget)? != p.journal {
        return Err(Failure::Journal);
    }
    restore_large(folder, p, disk, continued).await?;
    let mut large = BTreeMap::new();
    if files(folder, &work, given, &mut budget, &mut large)? != p.files || large != p.large {
        return Err(Failure::Workspace);
    }
    let dir = local_dir(folder, given, account_tmp)?;
    if !continued || account_tmp.is_some() {
        if dir
            .entries()
            .map_err(|_| Failure::SessionFiles)?
            .any(|e| !e.is_ok_and(|e| matches!(e.file_name().to_bytes(), b"." | b"..")))
        {
            return Err(Failure::SessionFiles);
        }
        for (name, file) in &p.local {
            let path = Path::new(name);
            dir.at(path.parent().ok_or(Failure::SessionFiles)?)
                .and_then(|d| {
                    d.write_with(
                        path.file_name().unwrap(),
                        &file.bytes,
                        Mode::from_raw_mode(0o600),
                    )
                })
                .map_err(|_| Failure::SessionFiles)?;
        }
    }
    if local_files(&dir, given, &mut budget)? != p.local {
        return Err(Failure::SessionFiles);
    }
    before.extend(p.files.keys().cloned());
    before.extend(p.large.keys().cloned());
    before.extend(p.deleted.iter().cloned());
    core.restored(
        Held {
            run: given.run,
            claim: given.claim,
        },
        Restored {
            revision,
            digest: save.digest.clone(),
        },
    )
    .await
    .map_err(|_| Failure::Confirmation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::fs;
    use uuid::Uuid;

    #[tokio::test]
    async fn a_checkout_runs_no_command_of_the_workers_git_settings() {
        use crate::test_support::{git, script};
        for missing in ["base", "head"] {
            let temp = TempDir::new("worker_git_settings");
            let origin = temp.path().join("origin");
            fs::create_dir(&origin).unwrap();
            git(&origin, &["init", "-q", "-b", "main"]);
            git(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
            let task = Uuid::new_v4();
            let mut given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&temp.path().join("node"), task).unwrap();
            folder.checkout(&given).await.unwrap();
            let base = git(&folder.work, &["rev-parse", "HEAD"]);
            git(
                &folder.work,
                &["commit", "-q", "--allow-empty", "-m", "two"],
            );
            let head = git(&folder.work, &["rev-parse", "HEAD"]);
            given.workspace_head = Some(head.clone());
            given.pinned = serde_json::from_value(serde_json::json!({
                "node": lina_core::VERSION, "setup": "s", "checkout": base,
            }))
            .unwrap();
            assert!(
                folder.checkout(&given).await.unwrap().0,
                "the set-up reaches the check"
            );
            let ran = temp.path().join("ran");
            script(
                temp.path(),
                "program",
                &format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display()),
            );
            let program = temp.path().join("program");
            git(&folder.work, &["config", "remote.origin.promisor", "true"]);
            git(
                &folder.work,
                &[
                    "config",
                    "remote.origin.uploadpack",
                    program.to_str().unwrap(),
                ],
            );
            let id = if missing == "base" { &base } else { &head };
            fs::remove_file(
                folder
                    .work
                    .join(".git/objects")
                    .join(&id[..2])
                    .join(&id[2..]),
            )
            .unwrap();
            let end = folder.checkout(&given).await;
            assert!(
                !ran.exists(),
                "{missing} missing: a command of the worker ran outside its sandbox"
            );
            assert!(end.is_err());
        }
    }

    #[tokio::test]
    async fn session_files_are_private_to_the_run_and_share_the_snapshot_budget() {
        let temp = TempDir::new("local");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let given: Given = serde_json::from_value(serde_json::json!({
            "run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":Uuid::new_v4(),"brief":"",
            "checkpoint":{"generation":1},
            "secrets":[{"item":"sample","env":"SAMPLE","file":false,"value":"c2FtcGxl"}]
        }))
        .unwrap();
        let run = given.run.to_string();
        let root = folder.root.join(&run);
        let home = root.join("home");
        let notes = home.join("sessions").join(run).join("local/notes");
        fs::create_dir_all(&notes).unwrap();
        fs::create_dir_all(home.join("sessions/other/local")).unwrap();
        fs::write(home.join("sessions/other/local/other.md"), "sample").unwrap();
        fs::write(home.join("agent.db"), "sample").unwrap();
        fs::write(root.join("session.jsonl"), "{\"line\":\"{}\"}\n").unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        fs::write(folder.work.join("work.txt"), "work").unwrap();
        // The worker can put a link in the place of a folder after the inventory.
        std::os::unix::fs::symlink(&home, folder.work.join("swapped")).unwrap();
        fs::write(home.join("private"), "private").unwrap();
        assert!(
            read(
                &folder.opened_work().unwrap(),
                "swapped/private",
                &mut 100,
                &given
            )
            .is_err()
        );
        fs::remove_file(folder.work.join("swapped")).unwrap();
        fs::remove_file(home.join("private")).unwrap();
        let capture = async || snapshot(&folder, &given, None, &BTreeSet::new()).await;
        let note = notes.join("note.md");
        fs::write(&note, "memo").unwrap();
        let mut saved = capture().await.unwrap();
        assert_eq!(saved.pair.local.len(), 1);
        assert_eq!(saved.pair.local["notes/note.md"].bytes, b"memo");
        for name in ["../note", "/note", "auth.json", "grants/file", ".hidden"] {
            assert!(!local_name(name));
        }
        for (name, text) in [
            ("sample.md", "memo"),
            ("note.md", "sample"),
            ("note.md", &given.claim.to_string()),
            ("note.md", "\0"),
        ] {
            fs::write(notes.join(name), text).unwrap();
            assert!(capture().await.is_err());
            fs::remove_file(notes.join(name)).unwrap();
        }
        let file = saved.pair.local.get_mut("notes/note.md").unwrap();
        file.sha256 = hash(b"else");
        saved.digest = saved.pair.digest();
        assert!(saved.check(given.run).is_err());
        File::create(note)
            .unwrap()
            .set_len((MAX_UNENCODED_BYTES - saved.pair.journal_size - 3) as u64)
            .unwrap();
        assert!(matches!(capture().await, Err(Failure::SessionFiles)));
    }

    /// Another folder takes the place of `work/` between the opening and the first read of the save.
    #[test]
    fn a_checkpoint_holds_only_what_the_folder_it_opened_holds() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = TempDir::new("checkpoint_moved");
        let given: Given = serde_json::from_value(serde_json::json!({
            "run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":Uuid::new_v4(),"brief":"",
            "repo":"origin","checkpoint":{"generation":1}
        }))
        .unwrap();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        let session = folder.root.join(given.run.to_string());
        fs::create_dir_all(
            session
                .join("home/sessions")
                .join(given.run.to_string())
                .join("local"),
        )
        .unwrap();
        fs::write(session.join("session.jsonl"), "{\"line\":\"{}\"}\n").unwrap();
        let cache = &folder.shared()[1];
        fs::create_dir_all(cache).unwrap();
        let other = temp.path().join("other");
        for (work, whose, head) in [(&folder.work, "own", "a"), (&other, "other", "b")] {
            fs::create_dir_all(work.join(".git")).unwrap();
            fs::write(work.join(".git/HEAD"), head.repeat(40)).unwrap();
            fs::write(work.join("notes.md"), whose).unwrap();
            fs::write(work.join(format!("{whose}.md")), "").unwrap();
            let kept = cache.join(hash(whose.as_bytes()));
            fs::write(&kept, whose).unwrap();
            fs::set_permissions(&kept, PermissionsExt::from_mode(0o444)).unwrap();
            fs::create_dir(work.join("large")).unwrap();
            symlink(&kept, work.join("large").join(hash(whose.as_bytes()))).unwrap();
        }
        let work = folder.opened_work().unwrap();
        fs::rename(&folder.work, temp.path().join("aside")).unwrap();
        fs::rename(&other, &folder.work).unwrap();
        let pair = save(&folder, &work, &given, None, &BTreeSet::new())
            .unwrap()
            .pair;
        let head = pair.workspace_head;
        assert_eq!(
            head,
            Some("a".repeat(40)),
            "another folder's commit is saved"
        );
        let names: Vec<_> = pair.files.keys().collect();
        assert_eq!(
            names,
            ["notes.md", "own.md"],
            "another folder's files are saved"
        );
        assert_eq!(
            pair.files["notes.md"].bytes, b"own",
            "another folder's text is saved"
        );
        let large: Vec<_> = pair.large.keys().collect();
        let own = format!("large/{}", hash(b"own"));
        assert_eq!(large, [&own], "another folder's large file is saved");
    }

    #[tokio::test]
    async fn a_checkpoint_takes_nothing_from_where_a_swapped_folder_leads() {
        for whole in [false, true] {
            let temp = TempDir::new("checkpoint_swapped");
            let given: Given = serde_json::from_value(serde_json::json!({
                "run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":Uuid::new_v4(),"brief":"",
                "checkpoint":{"generation":1}
            }))
            .unwrap();
            let run = given.run.to_string();
            let folder = Folder::open(temp.path(), given.task).unwrap();
            let other = temp.path().join("other");
            for (root, whose) in [(&folder.root, "own"), (&other, "other")] {
                let session = root.join(&run);
                fs::create_dir_all(root.join("work")).unwrap();
                fs::create_dir_all(session.join("home/sessions").join(&run).join("local")).unwrap();
                fs::write(root.join("work/notes.md"), whose).unwrap();
                fs::write(session.join("session.jsonl"), "{\"line\":\"{}\"}\n").unwrap();
            }
            let none = BTreeSet::new();
            let own = snapshot(&folder, &given, None, &none).await.unwrap();
            assert_eq!(own.pair.files["notes.md"].bytes, b"own");
            let (at, to) = if whole {
                (&folder.root, other)
            } else {
                (&folder.work, other.join("work"))
            };
            fs::rename(at, temp.path().join("aside")).unwrap();
            std::os::unix::fs::symlink(to, at).unwrap();
            let taken = snapshot(&folder, &given, None, &none).await;
            let taken = taken.is_ok_and(|save| save.pair.files["notes.md"].bytes == b"other");
            assert!(
                !taken,
                "whole {whole}: the checkpoint holds another task's file"
            );
        }
    }

    #[test]
    fn a_restore_changes_nothing_where_a_swapped_folder_leads() {
        for whole in [false, true] {
            let temp = TempDir::new("restore_swapped");
            let (folder, pair, existing) = replacement(&temp);
            let other = temp.path().join("other");
            fs::create_dir(&other).unwrap();
            let at = if whole { &folder.root } else { &folder.work };
            fs::rename(at, temp.path().join("aside")).unwrap();
            std::os::unix::fs::symlink(&other, at).unwrap();
            let _ = materialize(&folder, &pair, &existing, &[]);
            let made = fs::read_dir(&other).unwrap().count();
            assert_eq!(made, 0, "whole {whole}: the restore wrote there");
        }
    }

    fn replacement(temp: &TempDir) -> (Folder, Pair, BTreeSet<String>) {
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let target = folder.work.join("reports");
        fs::create_dir_all(target.join("old")).unwrap();
        fs::write(target.join("old/a"), "a").unwrap();
        fs::write(target.join("b"), "b").unwrap();
        let bytes = b"new".to_vec();
        let file = SavedFile {
            executable: false,
            size: bytes.len(),
            sha256: hash(&bytes),
            bytes,
        };
        let pair = Pair {
            run: Uuid::new_v4(),
            workspace_head: None,
            generation: 1,
            parent: None,
            files: BTreeMap::from([("reports".into(), file)]),
            local: BTreeMap::new(),
            large: BTreeMap::new(),
            deleted: vec!["reports/b".into(), "reports/old/a".into()],
            journal: String::new(),
            journal_size: 0,
            journal_digest: hash(b""),
        };
        let mut existing = BTreeSet::new();
        inventory(&folder.opened_work().unwrap(), Path::new(""), &mut existing).unwrap();
        (folder, pair, existing)
    }

    #[test]
    fn restore_replaces_only_empty_directories_after_recorded_deletions() {
        let temp = TempDir::new("restore");
        let (folder, pair, existing) = replacement(&temp);
        materialize(&folder, &pair, &existing, &[]).unwrap();
        assert_eq!(fs::read(folder.work.join("reports")).unwrap(), b"new");
    }

    #[test]
    fn restore_preserves_unlisted_contents_when_a_deleted_file_changes_type() {
        for link in [false, true] {
            let temp = TempDir::new("swapped");
            let (folder, pair, existing) = replacement(&temp);
            let stale = folder.work.join("reports/b");
            fs::remove_file(&stale).unwrap();
            if link {
                std::os::unix::fs::symlink(temp.path(), &stale).unwrap();
            } else {
                fs::create_dir(&stale).unwrap();
            }
            fs::write(stale.join("extra"), b"keep").unwrap();
            assert!(matches!(
                materialize(&folder, &pair, &existing, &[]),
                Err(Failure::Workspace)
            ));
            assert_eq!(stale.is_symlink(), link);
            assert_eq!(fs::read(stale.join("extra")).unwrap(), b"keep");
        }
    }

    #[test]
    fn restore_preserves_unlisted_files_and_links_added_after_inventory() {
        for link in [false, true] {
            let temp = TempDir::new("preserve");
            let (folder, pair, existing) = replacement(&temp);
            let extra = folder.work.join("reports/old/extra");
            let outside = temp.path().join("outside");
            fs::write(&outside, b"keep").unwrap();
            if link {
                std::os::unix::fs::symlink(&outside, &extra).unwrap();
            } else {
                fs::write(&extra, b"keep").unwrap();
            }
            assert!(matches!(
                materialize(&folder, &pair, &existing, &[]),
                Err(Failure::Workspace)
            ));
            assert_eq!(extra.is_symlink(), link);
            assert_eq!(fs::read(extra).unwrap(), b"keep");
            assert_eq!(fs::read(outside).unwrap(), b"keep");
        }
    }
}
