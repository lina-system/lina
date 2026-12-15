use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use lina_core::goals::resume::{
    Assignment, Failure, MAX_UNENCODED_BYTES, Pair, Restored, Save, SavedFile, allowed, hash,
};
use lina_core::permissions::redact;
use rustix::fs::Mode;

use crate::folder::{Dir, Folder};
use crate::protocol::{Core, Given, Held};
use crate::secrets::Search;

fn inventory(root: &Path, rel: &Path, paths: &mut BTreeSet<String>) -> Result<(), Failure> {
    for item in fs::read_dir(root.join(rel)).map_err(|_| Failure::Workspace)? {
        let item = item.map_err(|_| Failure::Workspace)?;
        if item.file_name() == ".git" && rel.as_os_str().is_empty() {
            continue;
        }
        let path = rel.join(item.file_name());
        let name = path
            .to_str()
            .filter(|n| allowed(n))
            .ok_or(Failure::Workspace)?;
        let kind = item.file_type().map_err(|_| Failure::Workspace)?;
        if kind.is_dir() {
            inventory(root, &path, paths)?
        } else if kind.is_file() {
            paths.insert(name.to_owned());
        } else {
            return Err(Failure::Workspace);
        }
    }
    Ok(())
}

fn read(path: &Path, budget: &mut usize, given: &Given) -> Result<(Vec<u8>, bool), Failure> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Failure::Workspace)?;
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

fn files(
    folder: &Folder,
    given: &Given,
    budget: &mut usize,
) -> Result<BTreeMap<String, SavedFile>, Failure> {
    let mut names = BTreeSet::new();
    inventory(&folder.work, Path::new(""), &mut names)?;
    names
        .into_iter()
        .map(|name| {
            let (bytes, executable) = read(&folder.work.join(&name), budget, given)?;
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
    let dir = folder.root.join(given.run.to_string());
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Failure::MissingJournal);
    }
    let path = dir.join("session.jsonl");
    if !path.exists() {
        return Err(Failure::MissingJournal);
    }
    let (bytes, _) = read(&path, budget, given).map_err(|_| Failure::Journal)?;
    String::from_utf8(bytes).map_err(|_| Failure::Journal)
}

pub(super) fn snapshot(
    folder: &Folder,
    given: &Given,
    before: &BTreeSet<String>,
) -> Result<Save, Failure> {
    let assignment = given.checkpoint.as_ref().ok_or(Failure::Snapshot)?;
    let mut budget = MAX_UNENCODED_BYTES;
    let journal = journal(folder, given, &mut budget)?;
    let files = files(folder, given, &mut budget)?;
    let deleted = before
        .iter()
        .filter(|n| !files.contains_key(*n))
        .cloned()
        .collect();
    let pair = Pair {
        run: given.run,
        generation: assignment.generation,
        parent: assignment.revision,
        files,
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
    Ok(save)
}

fn materialize(folder: &Folder, pair: &Pair, existing: &BTreeSet<String>) -> Result<(), Failure> {
    if existing
        .iter()
        .any(|n| !pair.files.contains_key(n) && !pair.deleted.contains(n))
    {
        return Err(Failure::Workspace);
    }
    let root = Dir::open(&folder.work, "").map_err(|_| Failure::Workspace)?;
    for name in &pair.deleted {
        if existing.contains(name) {
            let path = Path::new(name);
            root.at(path.parent().ok_or(Failure::Workspace)?)
                .and_then(|d| d.remove(path.file_name().unwrap()))
                .map_err(|_| Failure::Workspace)?;
        }
    }
    for (name, file) in &pair.files {
        let path = Path::new(name);
        let mode = Mode::from_raw_mode(if file.executable { 0o700 } else { 0o600 });
        root.at(path.parent().ok_or(Failure::Workspace)?)
            .and_then(|d| d.write_with(path.file_name().unwrap(), &file.bytes, mode))
            .map_err(|_| Failure::Workspace)?;
    }
    let dir = Dir::open(&folder.root, pair.run.to_string()).map_err(|_| Failure::Journal)?;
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
    inventory(&folder.work, Path::new(""), before)?;
    let Some(save) = restore else { return Ok(()) };
    let revision = revision.ok_or(Failure::Confirmation)?;
    save.check(given.run).map_err(|_| Failure::Snapshot)?;
    let p = &save.pair;
    if !continued {
        if folder
            .root
            .join(given.run.to_string())
            .join("session.jsonl")
            .exists()
        {
            return Err(Failure::Workspace);
        }
        materialize(folder, p, before)?;
    }
    let mut budget = MAX_UNENCODED_BYTES;
    if journal(folder, given, &mut budget)? != p.journal {
        return Err(Failure::Journal);
    }
    if files(folder, given, &mut budget)? != p.files {
        return Err(Failure::Workspace);
    }
    before.extend(p.files.keys().cloned());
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
