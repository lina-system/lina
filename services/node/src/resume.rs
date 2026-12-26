use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use lina_core::goals::contract::resume::{
    Assignment, Failure, MAX_UNENCODED_BYTES, Pair, Restored, Save, SavedFile, allowed, hash,
    local_name,
};
use lina_core::large_files::{LARGEST, Pointer};
use lina_core::permissions::redact;
use lina_core::wire::worker::Journal;
use rustix::fs::{FileType, Mode};

use super::engine;
use crate::disk;
use crate::folder::{Checkout, Dir, Folder, SetUp, holder, note};
use crate::protocol::{Core, Given, Held};
use crate::secrets::Search;

/// Provisional: how long a claim whose start the core has accepted waits for a clone of its repository.
pub(super) const CLONE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The longest pause between two clones in that time.
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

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
    let (dir, name) = (folder.journals(), Journal::name(given.run));
    if !dir.kind(&name).is_ok_and(|kind| kind.is_some()) {
        return Err(Failure::MissingJournal);
    }
    let file = dir.regular(&name).ok().flatten();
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
    save(folder, &work, given, account_tmp, before, Dir::stat).await
}

/// `path` for the task log, without the handed secrets and the claim, which is the run's key to the model in any letter
/// case. All are found in the original path and overlapping ones are joined, so no part of one is left over.
fn hidden(given: &Given, path: &str) -> String {
    let bytes = path.as_bytes();
    let mut found = Vec::new();
    let mut find = |value: &[u8], same: fn(&[u8], &[u8]) -> bool| {
        if !value.is_empty() {
            let at = bytes.windows(value.len()).enumerate();
            let at = at.filter(|(_, part)| same(part, value));
            found.extend(at.map(|(start, _)| (start, start + value.len())));
        }
    };
    find(
        given.claim.to_string().as_bytes(),
        <[u8]>::eq_ignore_ascii_case,
    );
    for secret in &given.secrets {
        for value in crate::secrets::spellings(&secret.value) {
            find(&value, |a, b| a == b);
        }
    }
    found.sort_unstable();
    let (mut shown, mut end) = (Vec::new(), 0);
    for (start, stop) in found {
        if start >= end {
            shown.extend_from_slice(&bytes[end..start]);
            shown.extend_from_slice(redact::SECRET.as_bytes());
        }
        end = end.max(stop);
    }
    shown.extend_from_slice(&bytes[end..]);
    String::from_utf8_lossy(&shown).into_owned()
}

/// Nothing also for a name longer than this disk allows: it was never written here, so it shares no entry.
fn written<T>(found: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match found {
        Err(e) if e.kind() == ErrorKind::InvalidFilename => Ok(None),
        found => disk::present(found),
    }
}

/// `ls-tree -r` lists each subtree together. Compare siblings at each level, keeping a full
/// committed path for the diagnostic even when the shared entry is a folder.
fn collision<'a>(
    work: &Dir,
    paths: &[&'a str],
    stat: impl Fn(&Dir, &OsStr) -> std::io::Result<rustix::fs::Stat>,
) -> std::io::Result<Option<(&'a str, &'a str)>> {
    let mut pending = vec![("", paths)];
    while let Some((prefix, paths)) = pending.pop() {
        if paths.len() < 2 {
            continue;
        }
        let child = |path: &'a str| {
            let rest = &path[prefix.len()..];
            rest.split_once('/').map_or(rest, |(name, _)| name)
        };
        let mut siblings = Vec::new();
        for group in paths.chunk_by(|a, b| child(a) == child(b)) {
            let path = group[0];
            let name = child(path);
            siblings.push((OsStr::new(name), path));
            if group.len() > 1 {
                let end = prefix.len() + name.len();
                if group.iter().any(|p| p.len() == end) {
                    return Err(ErrorKind::InvalidData.into());
                }
                pending.push((&path[..=end], group));
            }
        }
        if siblings.len() < 2 {
            continue;
        }
        let Some(dir) = written(work.below(prefix))?.flatten() else {
            continue;
        };
        let listed: HashSet<_> = dir.names()?.into_iter().collect();
        // Two listed names are distinct entries even for hard links. Only an unlisted
        // spelling that still resolves can be an alias, possibly of another unlisted name.
        let mut aliases = HashMap::new();
        for &(name, path) in &siblings {
            if !listed.contains(name)
                && let Some(found) = written(stat(&dir, name))?
                && let Some(other) = aliases.insert((found.st_dev, found.st_ino), path)
            {
                return Ok(Some((other, path)));
            }
        }
        if !aliases.is_empty() {
            for (name, path) in siblings {
                if listed.contains(name) {
                    let found = stat(&dir, name)?;
                    if let Some(&other) = aliases.get(&(found.st_dev, found.st_ino)) {
                        return Ok(Some((other, path)));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// Saves what the opened folder `work` holds. Its commit, that commit's list and the files come only from there and never by its path, where
/// another folder may stand by now.
async fn save(
    folder: &Folder,
    work: &Dir,
    given: &Given,
    account_tmp: Option<&Path>,
    before: &BTreeSet<String>,
    stat: impl Fn(&Dir, &OsStr) -> std::io::Result<rustix::fs::Stat>,
) -> Result<Save, Failure> {
    let assignment = given.checkpoint.as_ref().ok_or(Failure::Snapshot)?;
    let mut known = before.clone();
    let workspace_head = if given.repo.is_some() {
        let head = Folder::revision_in(work).map_err(|_| Failure::Snapshot)?;
        // A clone of this commit holds these, also the ones that were gone before this claim took its inventory. One
        // that `inventory` refuses would stop every restore, so there is nothing to save then.
        let most = MAX_UNENCODED_BYTES as u64;
        let tracked = folder.tracked(work, &head, most).await;
        let tracked = tracked.map_err(|_| Failure::Snapshot)?;
        let mut paths = Vec::new();
        for entry in tracked.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let entry = str::from_utf8(entry).ok().and_then(|e| e.split_once('\t'));
            let (kind, name) = entry.ok_or(Failure::Snapshot)?;
            let link = kind.starts_with("120000") && !name.starts_with("large/");
            if link || !allowed(name) {
                return Err(Failure::Snapshot);
            }
            paths.push(name);
        }
        if let Some((first, second)) =
            collision(work, &paths, stat).map_err(|_| Failure::Snapshot)?
        {
            let quoted = |path| serde_json::Value::String(hidden(given, path));
            let (first, second) = (quoted(first), quoted(second));
            note(
                &folder.log,
                format_args!(
                    "cannot save: committed paths {first} and {second} share one entry on this disk"
                ),
            );
            return Err(Failure::Snapshot);
        }
        known.extend(paths.into_iter().map(str::to_owned));
        Some(head)
    } else {
        None
    };
    let mut budget = MAX_UNENCODED_BYTES;
    let journal = journal(folder, given, &mut budget)?;
    let mut large = BTreeMap::new();
    let files = files(folder, work, given, &mut budget, &mut large)?;
    let local = local_files(&local_dir(folder, given, account_tmp)?, given, &mut budget)?;
    let deleted = known
        .into_iter()
        .filter(|n| !files.contains_key(n) && !large.contains_key(n))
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
    folder
        .journals()
        .write_with(
            Journal::name(pair.run),
            pair.journal.as_bytes(),
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| Failure::Journal)
}

/// Makes the run's folder ready for this claim's session. What an evicted claim of the run left here is moved aside
/// (lina#2092), so two claims never share a session: a run with no saved revision starts a new one in the work folder as
/// it stands, and a run with one goes back to it. The folder of the claim that saved the revision stays, and `prepare`
/// compares it.
pub(super) async fn take_over(
    core: &Core,
    folder: &Folder,
    given: &mut Given,
    workspace: (bool, Option<Checkout>),
    clone_limit: Duration,
) -> Result<(bool, Option<Checkout>), SetUp> {
    let run = given.run.to_string();
    let saved = given.checkpoint.as_ref().and_then(|c| c.restore.as_ref());
    let evicted = match saved {
        Some(save) => match disk::present(folder.task().open_file(&holder(given.run)))? {
            Some(file) => {
                let mut generation = String::new();
                file.take(32).read_to_string(&mut generation)?;
                generation != save.pair.generation.to_string()
            }
            None => false,
        },
        None => true,
    };
    // Before anything is moved or restored, so the next claim does it again when this one is stopped on the way.
    folder.hold(given)?;
    if !evicted {
        return Ok(workspace);
    }
    let left = folder.task().folder(&run)?;
    let (journals, journal) = (folder.journals(), Journal::name(given.run));
    let has_journal = journals.kind(&journal)?.is_some();
    if has_journal {
        let held = Held {
            run: given.run,
            claim: given.claim,
        };
        engine::recover_usage(core, folder, held).await?;
    }
    let restore = saved
        .filter(|_| workspace.0)
        .map(|save| save.pair.workspace_head.clone());
    if restore.is_some() {
        folder.set_aside(
            &folder.opened_work()?,
            "the run goes back to its saved revision",
        )?;
    }
    let aside = format!("{run}.before-{}", given.claim_generation);
    if has_journal {
        journals.rename(journal.as_ref(), format!("{aside}.jsonl").as_ref())?;
    }
    if left.is_some() {
        note(
            &folder.log,
            format_args!(
                "an earlier claim of the run was moved off this node; what it left is kept in {aside} in the task's folder"
            ),
        );
        folder.task().rename(run.as_ref(), aside.as_ref())?;
    }
    let Some(head) = restore else {
        return Ok(workspace);
    };
    given.workspace_head = head;
    // The core has accepted the start, so giving up at once would end a run whose saved revision is fine.
    let clone = async {
        let mut pause = crate::PAUSE;
        loop {
            match folder.checkout(given, core.repository(given)).await {
                Err(error)
                    if matches!(&error, SetUp::Git(step) if step == "clone")
                        || matches!(&error, SetUp::Io(e) if e.kind() == ErrorKind::StorageFull) =>
                {
                    note(
                        &folder.log,
                        format_args!("the clone failed: {error}; trying it again"),
                    );
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(LONGEST_PAUSE);
                }
                // The run's own work was set aside above, so what a failed try left at `work` is only a new clone.
                made => return made.map(|(_, checkout)| (false, checkout)),
            }
        }
    };
    tokio::time::timeout(clone_limit, clone)
        .await
        .unwrap_or_else(|_| {
            note(&folder.log, "no clone was made in time; giving up");
            Err(SetUp::Restore(Failure::Repository))
        })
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
        let left = folder.journals().kind(Journal::name(given.run));
        if left.is_ok_and(|kind| kind.is_some()) {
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
    use crate::test_support::{TempDir, git, script};
    use serde_json::{Value, json};
    use std::fs;
    use uuid::Uuid;

    /// A code run and its origin, claimed again and again on one node. A claim is stopped by not going on with it.
    struct Claims {
        temp: TempDir,
        origin: std::path::PathBuf,
        head: String,
        run: Uuid,
        task: Uuid,
        core: Core,
    }

    fn journal_at(folder: &Folder, run: Uuid) -> std::path::PathBuf {
        let journals = folder.journals().path().unwrap();
        journals.join(Journal::name(run))
    }

    impl Claims {
        fn new(tag: &str) -> Self {
            let temp = TempDir::new(tag);
            let origin = temp.path().join("origin");
            fs::create_dir(&origin).unwrap();
            git(&origin, &["init", "-q", "-b", "main"]);
            fs::write(origin.join("tracked"), "tracked").unwrap();
            git(&origin, &["add", "tracked"]);
            git(&origin, &["commit", "-qm", "one"]);
            Self {
                head: git(&origin, &["rev-parse", "HEAD"]),
                origin,
                temp,
                run: Uuid::new_v4(),
                task: Uuid::new_v4(),
                // No core listens there, so a complete restore ends in `Confirmation`.
                core: Core::new("http://127.0.0.1:1", "test".into()).unwrap(),
            }
        }

        fn node(&self, name: &str) -> Folder {
            Folder::open(&self.temp.path().join(name), self.task).unwrap()
        }

        fn given(&self, generation: i64, saved: Option<&Value>) -> Given {
            serde_json::from_value(json!({
                "run": self.run, "claim": Uuid::new_v4(), "claim_generation": generation,
                "task": self.task, "tool": "lina-engine", "repo": self.origin, "base": "main",
                "workspace_head": saved.map(|save| save["pair"]["workspace_head"].clone()),
                "pinned": {"node": lina_core::VERSION, "setup": "s", "checkout": self.head},
                "checkpoint": {"generation": generation, "revision": saved.map(|_| 1), "restore": saved},
            }))
            .unwrap()
        }

        async fn take(
            &self,
            folder: &Folder,
            given: &mut Given,
        ) -> Result<(bool, Option<Checkout>), SetUp> {
            self.take_within(folder, given, Duration::from_secs(3600))
                .await
        }

        /// As `take`, with the time after which no other clone is started.
        async fn take_within(
            &self,
            folder: &Folder,
            given: &mut Given,
            limit: Duration,
        ) -> Result<(bool, Option<Checkout>), SetUp> {
            let workspace = folder.checkout(given, self.core.repository(given)).await?;
            take_over(&self.core, folder, given, workspace, limit).await
        }

        /// What the engine session of the run writes first.
        fn session(&self, folder: &Folder) {
            let dir = folder.root.join(self.run.to_string());
            fs::create_dir_all(dir.join("home")).unwrap();
            fs::write(journal_at(folder, self.run), "{\"line\":\"{}\"}\n").unwrap();
        }

        /// Claim `generation` works on and ends at a usage limit.
        async fn saved(&self, folder: &Folder, generation: i64) -> Value {
            serde_json::to_value(self.save(folder, generation).await.unwrap()).unwrap()
        }

        async fn save(&self, folder: &Folder, generation: i64) -> Result<Save, Failure> {
            let mut given = self.given(generation, None);
            let (continued, _) = self.take(folder, &mut given).await.unwrap();
            let mut before = BTreeSet::new();
            prepare(&self.core, folder, &given, continued, None, 0, &mut before)
                .await
                .unwrap();
            self.session(folder);
            snapshot(folder, &given, None, &before).await
        }

        async fn restored(&self, folder: &Folder, generation: i64, saved: &Value) {
            let mut given = self.given(generation, Some(saved));
            let (continued, _) = self.take(folder, &mut given).await.unwrap();
            let end = prepare(
                &self.core,
                folder,
                &given,
                continued,
                None,
                0,
                &mut BTreeSet::new(),
            )
            .await;
            assert!(matches!(end, Err(Failure::Confirmation)), "{end:?}");
        }
    }

    #[tokio::test]
    async fn a_save_names_both_committed_paths_that_share_one_disk_entry() {
        for (first, second) in [
            ("README", "readme"),
            ("src/Docs/a", "src/docs/b"),
            ("café", "cafe\u{301}"),
            ("CLAIM-A", "CLAIM-a"),
            ("CLAIM", "UPPER"),
        ] {
            let claims = Claims::new("save_alias");
            let node = claims.node("node");
            let mut given = claims.given(1, None);
            let claim = given.claim.to_string();
            let names = [first, second].map(|name| {
                let name = name.replace("CLAIM", &claim);
                name.replace("UPPER", &claim.to_uppercase())
            });
            let [first, second] = [&*names[0], &*names[1]];
            claims.take(&node, &mut given).await.unwrap();
            claims.session(&node);
            // Build the commit in the index so it can hold both names on any disk.
            let blob = git(&node.work, &["rev-parse", "HEAD:tracked"]);
            git(&node.work, &["config", "core.ignorecase", "false"]);
            git(&node.work, &["config", "core.precomposeunicode", "false"]);
            for name in [first, second] {
                let entry = format!("100644,{blob},{name}");
                git(
                    &node.work,
                    &["update-index", "--add", "--cacheinfo", &entry],
                );
            }
            git(&node.work, &["commit", "-qm", "two names"]);
            crate::test_support::write(&node.work.join(first), "edited");
            if first == "src/Docs/a" {
                fs::write(node.work.join("src/Docs/b"), "b").unwrap();
            }
            fs::write(node.work.join("untracked"), "new").unwrap();
            let work = node.opened_work().unwrap();
            let mut before = BTreeSet::new();
            inventory(&work, Path::new(""), &mut before).unwrap();
            if !node.work.join(second).exists() {
                let saved = snapshot(&node, &given, None, &before).await.unwrap();
                assert_eq!(saved.pair.deleted, [second]);
            }
            // On Linux only the lookup of the unlisted spelling needs to change.
            let (listed, alias) = first
                .split('/')
                .zip(second.split('/'))
                .find(|(a, b)| a != b)
                .unwrap();
            let lookup = |dir: &Dir, name: &OsStr| match dir.stat(name) {
                Err(e) if e.kind() == ErrorKind::NotFound && name == alias => {
                    dir.stat(listed.as_ref())
                }
                result => result,
            };
            let saved = save(&node, &work, &given, None, &before, lookup).await;
            assert!(matches!(saved, Err(Failure::Snapshot)), "{first}, {second}");
            let log = fs::read_to_string(node.root.join(crate::folder::LOG)).unwrap();
            for name in [first, second] {
                assert!(log.contains(&hidden(&given, name)), "{log}");
            }
            assert!(!log.to_lowercase().contains(&claim), "{log}");
            assert_eq!(fs::read(node.work.join(first)).unwrap(), b"edited");
            assert_eq!(fs::read(node.work.join("untracked")).unwrap(), b"new");
        }
    }

    #[test]
    fn a_logged_path_shows_no_part_of_the_claim_or_of_a_secret() {
        use crate::protocol::Handed;

        let mut given = Claims::new("hidden").given(1, None);
        given.claim = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".parse().unwrap();
        let claim = given.claim.to_string();
        let mixed: String = (claim.chars().enumerate())
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        let (start, end) = (
            format!("key-{}", &claim[..9]),
            format!("{}-key", &claim[28..]),
        );
        let mut wrong = Vec::new();
        for (secret, path, shown) in [
            ("", format!("a/{claim}/b"), "a/[secret]/b"),
            ("", format!("a/{}/b", claim.to_uppercase()), "a/[secret]/b"),
            ("", format!("é/{mixed}/{claim}"), "é/[secret]/[secret]"),
            (&start, format!("a/key-{claim}/b"), "a/[secret]/b"),
            (&end, format!("a/{claim}-key/b"), "a/[secret]/b"),
            (&claim[10..20], format!("a/{claim}/b"), "a/[secret]/b"),
            (&start, format!("{start}/README"), "[secret]/README"),
            (&start, "docs/README".to_owned(), "docs/README"),
        ] {
            given.secrets = vec![Handed {
                item: "key".to_owned(),
                env: "KEY".to_owned(),
                file: false,
                value: secret.into(),
            }];
            let was = hidden(&given, &path);
            if was != shown.replace("[secret]", redact::SECRET) {
                wrong.push((path, was));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn a_committed_name_too_long_for_the_disk_is_saved_as_deleted() {
        let claims = Claims::new("save_long");
        let node = claims.node("node");
        let mut given = claims.given(1, None);
        claims.take(&node, &mut given).await.unwrap();
        claims.session(&node);
        let blob = git(&node.work, &["rev-parse", "HEAD:tracked"]);
        let long = "long name ".repeat(26);
        let gone = [
            format!("{long}a"),
            format!("{long}b/a"),
            format!("{long}b/b"),
        ];
        for name in &gone {
            let entry = format!("100644,{blob},{name}");
            git(
                &node.work,
                &["update-index", "--add", "--cacheinfo", &entry],
            );
        }
        git(&node.work, &["commit", "-qm", "long names"]);
        let saved = snapshot(&node, &given, None, &BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(saved.pair.deleted, gone);
    }

    #[tokio::test]
    async fn an_uncommitted_case_only_rename_survives_a_fresh_clone() {
        let mut claims = Claims::new("save_rename");
        // A second committed name, so the names of the folder are compared.
        fs::write(claims.origin.join("other"), "other").unwrap();
        git(&claims.origin, &["add", "other"]);
        git(&claims.origin, &["commit", "-qm", "two"]);
        claims.head = git(&claims.origin, &["rev-parse", "HEAD"]);
        let node = claims.node("node");
        let mut given = claims.given(1, None);
        claims.take(&node, &mut given).await.unwrap();
        let mut before = BTreeSet::new();
        prepare(&claims.core, &node, &given, false, None, 0, &mut before)
            .await
            .unwrap();
        claims.session(&node);
        // In two steps: Linux does nothing for a change of case alone on a disk that ignores case.
        for (from, to) in [("tracked", "aside"), ("aside", "Tracked")] {
            fs::rename(node.work.join(from), node.work.join(to)).unwrap();
        }
        fs::write(node.work.join("Tracked"), "edited").unwrap();
        let save = snapshot(&node, &given, None, &before).await.unwrap();
        let empty = claims.node("empty");
        claims
            .restored(&empty, 2, &serde_json::to_value(save).unwrap())
            .await;
        let names = empty.opened_work().unwrap().names().unwrap();
        assert!(names.iter().any(|n| n == "Tracked"));
        assert!(!names.iter().any(|n| n == "tracked"));
        assert_eq!(fs::read(empty.work.join("Tracked")).unwrap(), b"edited");
    }

    #[tokio::test]
    async fn a_save_runs_no_command_of_the_workers_git_settings() {
        for missing in ["HEAD^{tree}", "HEAD"] {
            let claims = Claims::new("save_settings");
            let node = claims.node("node");
            let mut given = claims.given(1, None);
            claims.take(&node, &mut given).await.unwrap();
            claims.session(&node);
            let ran = claims.temp.path().join("ran");
            let body = format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display());
            script(claims.temp.path(), "program", &body);
            let program = claims.temp.path().join("program");
            let id = git(&node.work, &["rev-parse", missing]);
            git(&node.work, &["config", "remote.origin.promisor", "true"]);
            let named = [
                "config",
                "remote.origin.uploadpack",
                program.to_str().unwrap(),
            ];
            git(&node.work, &named);
            let object = node.work.join(".git/objects").join(&id[..2]).join(&id[2..]);
            fs::remove_file(object).unwrap();
            let end = snapshot(&node, &given, None, &BTreeSet::new()).await;
            assert!(
                !ran.exists(),
                "{missing}: a command of the worker ran outside its sandbox"
            );
            assert!(matches!(end, Err(Failure::Snapshot)), "{missing}");
        }
    }

    #[tokio::test]
    async fn a_save_stops_listing_a_commit_that_names_too_many_files() {
        let claims = Claims::new("save_endless");
        let node = claims.node("node");
        let mut given = claims.given(1, None);
        claims.take(&node, &mut given).await.unwrap();
        claims.session(&node);
        let make = |tree: &str| {
            let entry = |side: &str| format!("040000 tree {tree}\t{}\n", side.repeat(40));
            let list = claims.temp.path().join("list");
            fs::write(&list, entry("a") + &entry("b")).unwrap();
            let out = std::process::Command::new("git")
                .current_dir(&node.work)
                .arg("mktree")
                .stdin(File::open(&list).unwrap())
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        // Each tree holds the one before it twice, so a few small objects name 65,536 files.
        let mut tree = git(&node.work, &["rev-parse", "HEAD^{tree}"]);
        for _ in 0..16 {
            tree = make(&tree);
        }
        let commit = git(
            &node.work,
            &["commit-tree", "-p", "HEAD", "-m", "two", &tree],
        );
        git(&node.work, &["update-ref", "HEAD", &commit]);
        let end = snapshot(&node, &given, None, &BTreeSet::new()).await;
        assert!(
            matches!(end, Err(Failure::Snapshot)),
            "saved: {}",
            end.is_ok()
        );
    }

    #[tokio::test]
    async fn a_save_that_no_new_clone_could_take_is_refused() {
        for name in [".env", "link", " first"] {
            let claims = Claims::new("save_names");
            let node = claims.node("node");
            let mut evicted = claims.given(1, None);
            claims.take(&node, &mut evicted).await.unwrap();
            let path = node.work.join(name);
            if name == "link" {
                std::os::unix::fs::symlink("tracked", &path).unwrap();
            } else {
                fs::write(&path, "own").unwrap();
            }
            git(&node.work, &["add", "--", name]);
            git(&node.work, &["commit", "-qm", "two"]);
            claims.session(&node);
            fs::remove_file(&path).unwrap();
            let end = claims.save(&node, 2).await;
            if name == " first" {
                assert_eq!(end.unwrap().pair.deleted, [name]);
            } else {
                assert!(
                    matches!(end, Err(Failure::Snapshot)),
                    "{name}: saved {}",
                    end.is_ok()
                );
            }
        }
    }

    #[tokio::test]
    async fn a_reclaim_gives_up_an_origin_that_stays_away_and_names_the_clone() {
        let claims = Claims::new("origin_gone");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        let mut evicted = claims.given(2, Some(&saved));
        claims.take(&node, &mut evicted).await.unwrap();
        let away = claims.temp.path().join("away");
        fs::rename(&claims.origin, &away).unwrap();
        let mut next = claims.given(3, Some(&saved));
        let mut taking = std::pin::pin!(claims.take_within(&node, &mut next, Duration::ZERO));
        let again = async {
            let log = node.root.join(crate::folder::LOG);
            while fs::read_to_string(&log)
                .unwrap()
                .matches("the clone failed")
                .count()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let end = tokio::select! {
            biased;
            taken = &mut taking => taken.err(),
            waited = tokio::time::timeout(Duration::from_secs(60), again) => {
                waited.unwrap();
                panic!("the clone was tried again after its limit")
            }
        };
        assert_eq!(format!("{end:?}"), "Some(Restore(Repository))");
        fs::rename(&away, &claims.origin).unwrap();
        claims.restored(&node, 4, &saved).await;
    }

    #[tokio::test]
    async fn a_restore_stopped_before_its_session_exists_is_made_again() {
        let claims = Claims::new("restore_stopped");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        let mut evicted = claims.given(2, Some(&saved));
        assert!(claims.take(&node, &mut evicted).await.unwrap().0);
        fs::write(node.work.join("later"), "later").unwrap();
        // This claim sets everything aside and clones, and is stopped there.
        let mut stopped = claims.given(3, Some(&saved));
        assert!(!claims.take(&node, &mut stopped).await.unwrap().0);
        assert!(node.work.join("tracked").exists());
        assert!(!node.root.join(claims.run.to_string()).exists());
        claims.restored(&node, 4, &saved).await;
        assert!(!node.work.join("later").exists());
        // One claim is stopped between its two moves, and the next one right after its clone.
        node.set_aside(&node.opened_work().unwrap(), "stopped")
            .unwrap();
        node.checkout(&claims.given(5, Some(&saved)), None)
            .await
            .unwrap();
        claims.restored(&node, 6, &saved).await;
    }

    #[tokio::test]
    async fn a_tracked_file_an_evicted_claim_deleted_stays_deleted_in_a_later_restore() {
        let claims = Claims::new("restore_deleted");
        let node = claims.node("node");
        let mut evicted = claims.given(1, None);
        claims.take(&node, &mut evicted).await.unwrap();
        claims.session(&node);
        fs::remove_file(node.work.join("tracked")).unwrap();
        let saved = claims.saved(&node, 2).await;
        let empty = claims.node("empty");
        claims.restored(&empty, 3, &saved).await;
        assert!(!empty.work.join("tracked").exists());
    }

    #[tokio::test]
    async fn an_evicted_claims_work_on_another_branch_is_kept_beside_the_new_clone() {
        let claims = Claims::new("other_branch");
        let node = claims.node("node");
        let mut evicted = claims.given(1, None);
        claims.take(&node, &mut evicted).await.unwrap();
        claims.session(&node);
        git(&node.work, &["checkout", "-q", "--detach"]);
        fs::write(node.work.join("uncommitted"), "kept").unwrap();
        let mut next = claims.given(2, None);
        assert!(!claims.take(&node, &mut next).await.unwrap().0);
        assert!(!node.work.join("uncommitted").exists());
        let aside = node.root.join(format!("{}.before-2", claims.run));
        assert!(aside.is_dir() && claims.journal(".before-2").exists());
        let kept = node.kept().unwrap().names().unwrap();
        let [kept] = &kept[..] else {
            panic!("not one old work folder: {kept:?}")
        };
        let kept = node.root.join(crate::folder::KEPT).join(kept);
        assert_eq!(
            fs::read_to_string(kept.join("uncommitted")).unwrap(),
            "kept"
        );
    }

    #[tokio::test]
    async fn a_reclaim_waits_for_an_origin_that_is_away() {
        let claims = Claims::new("origin_away");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        let mut evicted = claims.given(2, Some(&saved));
        claims.take(&node, &mut evicted).await.unwrap();
        let away = claims.temp.path().join("away");
        fs::rename(&claims.origin, &away).unwrap();
        let mut next = claims.given(3, Some(&saved));
        let mut taking = std::pin::pin!(claims.take(&node, &mut next));
        let refused = async {
            let log = node.root.join(crate::folder::LOG);
            while !fs::read_to_string(&log)
                .unwrap()
                .contains("the clone failed")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            biased;
            taken = &mut taking => panic!("the claim gave up: {:?}", taken.err()),
            waited = tokio::time::timeout(Duration::from_secs(60), refused) => waited.unwrap(),
        }
        fs::rename(&away, &claims.origin).unwrap();
        let taken = tokio::time::timeout(Duration::from_secs(60), taking)
            .await
            .unwrap();
        assert!(!taken.unwrap().0 && node.work.join("tracked").exists());
        // A commit that origin does not have does not come by waiting.
        let mut lost = saved;
        lost["pair"]["workspace_head"] = json!("f".repeat(40));
        let mut last = claims.given(4, Some(&lost));
        last.workspace_head = Some(claims.head.clone());
        let taken = tokio::time::timeout(Duration::from_secs(60), claims.take(&node, &mut last));
        let end = taken.await.unwrap().err();
        assert!(
            matches!(&end, Some(SetUp::Git(step)) if step == "checkout"),
            "{end:?}"
        );
    }

    #[tokio::test]
    async fn a_run_sent_back_to_its_saved_revision_is_cloned_from_the_core_that_serves_it() {
        let mut claims = Claims::new("restore_served");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        let mut evicted = claims.given(2, Some(&saved));
        claims.take(&node, &mut evicted).await.unwrap();
        git(
            claims.temp.path(),
            &["clone", "-q", "--bare", "origin", "area.git"],
        );
        let bare = claims.temp.path().join("area.git");
        git(&bare, &["update-server-info"]);
        let mut next = claims.given(3, Some(&saved));
        (next.repo, next.repo_from_core) = (Some("area".to_owned()), true);
        claims.core = crate::test_support::serve(&bare, next.claim);
        let limit = Duration::from_secs(30);
        let (continued, checkout) = claims.take_within(&node, &mut next, limit).await.unwrap();
        assert!(!continued && checkout.is_some() && node.work.join("tracked").exists());
    }

    /// Each way clones or updates when the address is taken. The sign-in is made up. Git takes the query for a part of the
    /// folder's name, so no network is needed.
    #[tokio::test]
    async fn no_way_to_a_clone_goes_round_the_refusal_of_a_sign_in() {
        const SIGN_IN: &str = "made-up-sign-in";
        let claims = Claims::new("signed_in_clone");
        let (new, used) = (claims.node("new"), claims.node("used"));
        let saved = claims.saved(&used, 1).await;
        // Only a claim evicted after the save sends the next one back to the saved revision.
        let mut evicted = claims.given(2, Some(&saved));
        claims.take(&used, &mut evicted).await.unwrap();
        let origin = claims.temp.path().join(format!("origin?token={SIGN_IN}"));
        fs::rename(&claims.origin, &origin).unwrap();
        let given = |generation, saved| {
            let mut given = claims.given(generation, saved);
            given.repo = Some(format!("file://{}", origin.display()));
            given
        };

        let first = new.checkout(&given(3, None), None).await.err();
        let later = used.checkout(&given(3, None), None).await.err();
        let mut back = given(4, Some(&saved));
        let restore = take_over(
            &claims.core,
            &used,
            &mut back,
            (true, None),
            Duration::from_secs(3600),
        );
        let restored = tokio::time::timeout(Duration::from_secs(60), restore)
            .await
            .expect("the refusal is tried again")
            .err();

        let ways = [
            ("a new folder", first),
            ("the folder of an earlier run", later),
            ("the way back to a saved revision", restored),
        ];
        let taken: Vec<_> = ways
            .iter()
            .filter(|(_, end)| !matches!(end, Some(SetUp::SignIn)))
            .collect();
        assert!(taken.is_empty(), "not refused: {taken:?}");
        assert!(
            !new.work.exists() && !used.work.exists(),
            "a clone was made"
        );
        for folder in [&new, &used] {
            let log = fs::read_to_string(folder.root.join(crate::folder::LOG)).unwrap();
            assert!(!log.contains(SIGN_IN), "{log}");
        }
    }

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
            folder.checkout(&given, None).await.unwrap();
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
                folder.checkout(&given, None).await.unwrap().0,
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
            let end = folder.checkout(&given, None).await;
            assert!(
                !ran.exists(),
                "{missing} missing: a command of the worker ran outside its sandbox"
            );
            assert!(end.is_err());
        }
    }

    /// Runs in a child whose git copies a link to `/dev/full` into each new clone, so the node's last write to the clone
    /// finds a full disk, whatever room the machine has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_reclaim_waits_for_room_on_a_full_disk_and_keeps_its_saved_revision() {
        const CHILD: &str = "LINA_TEST_FULL_DISK";
        let Some(root) = std::env::var_os(CHILD).map(std::path::PathBuf::from) else {
            let temp = TempDir::new("full_disk");
            fs::create_dir_all(temp.path().join("template/info")).unwrap();
            let name = "a_reclaim_waits_for_room_on_a_full_disk_and_keeps_its_saved_revision";
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--nocapture", "--exact"])
                .arg(format!("drive::resume::tests::{name}"))
                .env(CHILD, temp.path())
                .env("GIT_TEMPLATE_DIR", temp.path().join("template"))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(
                child.success(),
                "the child failed; its own message is above"
            );
            assert!(temp.path().join("done").exists(), "the child ran no test");
            return;
        };
        let exclude = root.join("template/info/exclude");
        let fill = || std::os::unix::fs::symlink("/dev/full", &exclude).unwrap();
        let claims = Claims::new("disk_full");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        let mut evicted = claims.given(2, Some(&saved));
        claims.take(&node, &mut evicted).await.unwrap();
        // Once the failed try left nothing, and once a whole clone, as when the disk fills after the clone is handed over.
        for (generation, whole) in [(3, false), (5, true)] {
            let failed = || {
                let log = fs::read_to_string(node.root.join(crate::folder::LOG)).unwrap();
                log.matches("the clone failed: No space left on device")
                    .count()
            };
            let earlier = failed();
            fill();
            let mut next = claims.given(generation, Some(&saved));
            let mut taking = std::pin::pin!(claims.take(&node, &mut next));
            let refused = async {
                while failed() == earlier {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::select! {
                biased;
                taken = &mut taking => panic!("the full disk ended the claim: {:?}", taken.err()),
                waited = tokio::time::timeout(Duration::from_secs(60), refused) => waited.unwrap(),
            }
            fs::remove_file(&exclude).unwrap();
            if whole {
                let given = claims.given(generation, Some(&saved));
                node.checkout(&given, None).await.unwrap();
            }
            let taken = tokio::time::timeout(Duration::from_secs(60), taking).await;
            let (continued, _) = taken.unwrap().unwrap();
            assert!(!continued, "a new clone was taken for the run's own work");
            claims.restored(&node, generation + 1, &saved).await;
        }
        fill();
        let mut last = claims.given(7, Some(&saved));
        let end = claims.take_within(&node, &mut last, Duration::from_secs(1));
        let end = end.await.err();
        assert_eq!(format!("{end:?}"), "Some(Restore(Repository))");
        fs::remove_file(&exclude).unwrap();
        claims.restored(&node, 8, &saved).await;
        fs::write(root.join("done"), "").unwrap();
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
        fs::write(journal_at(&folder, given.run), "{\"line\":\"{}\"}\n").unwrap();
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
    #[tokio::test]
    async fn a_checkpoint_holds_only_what_the_folder_it_opened_holds() {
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
        fs::write(journal_at(&folder, given.run), "{\"line\":\"{}\"}\n").unwrap();
        let cache = &folder.shared()[1];
        fs::create_dir_all(cache).unwrap();
        let other = temp.path().join("other");
        for (work, whose) in [(&folder.work, "own"), (&other, "other")] {
            fs::create_dir_all(work).unwrap();
            git(work, &["init", "-q", "-b", "main"]);
            fs::write(work.join("notes.md"), whose).unwrap();
            fs::write(work.join(format!("{whose}.md")), "").unwrap();
            let gone = work.join(format!("{whose}-gone.md"));
            fs::write(&gone, "").unwrap();
            git(work, &["add", "."]);
            git(work, &["commit", "-qm", whose]);
            fs::remove_file(gone).unwrap();
            let kept = cache.join(hash(whose.as_bytes()));
            fs::write(&kept, whose).unwrap();
            fs::set_permissions(&kept, PermissionsExt::from_mode(0o444)).unwrap();
            fs::create_dir(work.join("large")).unwrap();
            symlink(&kept, work.join("large").join(hash(whose.as_bytes()))).unwrap();
        }
        let own_head = git(&folder.work, &["rev-parse", "HEAD"]);
        assert_ne!(own_head, git(&other, &["rev-parse", "HEAD"]));
        // The other folder's commit can be listed here too, so a save that took it would not fail for that.
        git(
            &folder.work,
            &["fetch", "-q", other.to_str().unwrap(), "main"],
        );
        let work = folder.opened_work().unwrap();
        fs::rename(&folder.work, temp.path().join("aside")).unwrap();
        fs::rename(&other, &folder.work).unwrap();
        let pair = save(&folder, &work, &given, None, &BTreeSet::new(), Dir::stat)
            .await
            .unwrap()
            .pair;
        let head = pair.workspace_head;
        assert_eq!(head, Some(own_head), "another folder's commit is saved");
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
        assert_eq!(
            pair.deleted,
            ["own-gone.md"],
            "another commit's files are saved as deleted"
        );
    }

    #[tokio::test]
    async fn a_checkpoint_takes_a_large_file_only_with_the_content_its_name_says() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = TempDir::new("checkpoint_large");
        let given: Given = serde_json::from_value(json!({
            "run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":Uuid::new_v4(),"brief":"",
            "checkpoint":{"generation":1}
        }))
        .unwrap();
        let run = given.run.to_string();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        let session = folder.root.join(&run);
        fs::create_dir_all(session.join("home/sessions").join(&run).join("local")).unwrap();
        fs::write(journal_at(&folder, given.run), "{\"line\":\"{}\"}\n").unwrap();
        let digest = hash(b"right");
        let kept = folder.shared()[1].join(&digest);
        let large = folder.work.join("large");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::create_dir_all(&large).unwrap();
        symlink(&kept, large.join(&digest)).unwrap();
        let mut ends = Vec::new();
        for content in ["right", "other"] {
            let _ = fs::remove_file(&kept);
            fs::write(&kept, content).unwrap();
            fs::set_permissions(&kept, PermissionsExt::from_mode(0o444)).unwrap();
            let saved = snapshot(&folder, &given, None, &BTreeSet::new()).await;
            ends.push(saved.map(|save| save.pair.large.len()));
        }
        assert!(
            matches!(ends[..], [Ok(1), Err(Failure::LargeFileMismatch)]),
            "the save with the right and with other content: {ends:?}"
        );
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
            }
            fs::write(journal_at(&folder, given.run), "{\"line\":\"{}\"}\n").unwrap();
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

    #[tokio::test]
    async fn a_claim_taken_over_changes_nothing_where_a_swapped_folder_leads() {
        let claims = Claims::new("take_over_swapped");
        let node = claims.node("node");
        let mut evicted = claims.given(1, None);
        claims.take(&node, &mut evicted).await.unwrap();
        claims.session(&node);
        let mut next = claims.given(2, None);
        let workspace = node.checkout(&next, None).await.unwrap();
        let (own, other) = (
            claims.temp.path().join("aside"),
            claims.temp.path().join("other"),
        );
        let run = claims.run.to_string();
        fs::create_dir_all(other.join(&run)).unwrap();
        // The node cuts a record off that was not written to its end.
        let session = other.join(Journal::name(claims.run));
        fs::write(&session, "{\"line\":\"{}\"}\n{\"li").unwrap();
        fs::rename(&node.root, &own).unwrap();
        std::os::unix::fs::symlink(&other, &node.root).unwrap();
        let journals = claims.swap_journals("node", &other);
        let limit = Duration::from_secs(3600);
        let taken = take_over(&claims.core, &node, &mut next, workspace, limit).await;
        assert_eq!(
            fs::read_to_string(&session).ok().as_deref(),
            Some("{\"line\":\"{}\"}\n{\"li"),
            "the session of another task was changed or moved"
        );
        assert!(taken.unwrap().0);
        assert!(own.join(format!("{run}.before-2")).is_dir());
        assert!(journals.join(format!("{run}.before-2.jsonl")).exists());
    }

    #[tokio::test]
    async fn a_restore_asks_for_an_old_session_only_in_the_task_folder_it_opened() {
        let claims = Claims::new("restore_asks");
        let saved = claims.saved(&claims.node("node"), 1).await;
        let empty = claims.node("empty");
        let mut given = claims.given(2, Some(&saved));
        let (continued, _) = claims.take(&empty, &mut given).await.unwrap();
        assert!(!continued);
        let other = claims.temp.path().join("other");
        let session = other.join(claims.run.to_string());
        fs::create_dir_all(&session).unwrap();
        fs::write(other.join(Journal::name(claims.run)), "").unwrap();
        fs::rename(&empty.root, claims.temp.path().join("aside")).unwrap();
        std::os::unix::fs::symlink(&other, &empty.root).unwrap();
        claims.swap_journals("empty", &other);
        let before = &mut BTreeSet::new();
        let end = prepare(&claims.core, &empty, &given, continued, None, 0, before).await;
        assert!(
            matches!(end, Err(Failure::Confirmation)),
            "a session behind the link ended the restore: {end:?}"
        );
    }

    /// A core that takes everything, and the IDs of the usage it was sent.
    async fn listening() -> (Core, tokio::sync::mpsc::UnboundedReceiver<Value>) {
        let (send, sent) = tokio::sync::mpsc::unbounded_channel();
        let router = axum::Router::new().fallback(async move |body: axum::Json<Value>| {
            if let Some(id) = body.0.get("request_id") {
                send.send(id.clone()).unwrap();
            }
            axum::http::StatusCode::NO_CONTENT
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (Core::new(&at, "test".into()).unwrap(), sent)
    }

    /// The journal of a session that has not reported the usage `id`.
    fn unreported(id: Uuid) -> String {
        let usage = json!({"usage": {"request_id": id, "model": "m", "measured": true,
            "provided": ["input", "output"], "prompt_tokens": 1, "input": 1, "output": 1, "cache_read": 0,
            "cache_write": 0, "started_at": 1, "duration_ms": 1, "failed": false}});
        format!("{{\"line\":\"{{}}\"}}\n{usage}\n")
    }

    impl Claims {
        /// Where a node before lina#2744 kept the journal of the run.
        fn old_place(&self) -> std::path::PathBuf {
            let at = format!("node/tasks/{}/{}/session.jsonl", self.task, self.run);
            self.temp.path().join(at)
        }

        /// The first start of this version on the folder `node`, which an older one left with `journal`.
        fn upgraded(&self, journal: &str) {
            let node = self.temp.path().join("node");
            disk::present(fs::remove_dir_all(node.join("journals"))).unwrap();
            crate::test_support::write(&self.old_place(), journal);
            crate::ready(&node).unwrap();
        }

        /// Puts a link to `other` where the journals of the task are in the node's folder `name`, and gives the place they
        /// have then.
        fn swap_journals(&self, name: &str, other: &Path) -> std::path::PathBuf {
            let at = self.temp.path().join(name).join("journals");
            let (own, aside) = (at.join(self.task.to_string()), at.join("aside"));
            fs::rename(&own, &aside).unwrap();
            std::os::unix::fs::symlink(other, own).unwrap();
            aside
        }

        fn journal(&self, name: &str) -> std::path::PathBuf {
            let at = format!("node/journals/{}/{}{name}.jsonl", self.task, self.run);
            self.temp.path().join(at)
        }
    }

    #[tokio::test]
    async fn a_run_goes_on_from_its_moved_journal_whatever_is_at_the_old_place() {
        let claims = Claims::new("resume_moved");
        let node = claims.node("node");
        let saved = claims.saved(&node, 1).await;
        drop(node);
        claims.upgraded("{\"line\":\"{}\"}\n");
        crate::test_support::write(&claims.old_place(), "{\"line\":\"{\\\"later\\\":1}\"}\n");
        crate::ready(&claims.temp.path().join("node")).unwrap();
        let node = claims.node("node");
        let mut given = claims.given(2, Some(&saved));
        let (continued, _) = claims.take(&node, &mut given).await.unwrap();
        assert!(
            continued,
            "set-up: the run does not go on in its work folder"
        );
        let before = &mut BTreeSet::new();
        let end = prepare(&claims.core, &node, &given, continued, None, 0, before).await;
        assert!(
            matches!(end, Err(Failure::Confirmation)),
            "the run does not go on from the moved journal: {end:?}"
        );
        let next = snapshot(&node, &given, None, before).await.unwrap();
        assert_eq!(next.pair.journal, "{\"line\":\"{}\"}\n");
    }

    #[tokio::test]
    async fn a_claim_taken_over_after_the_move_reports_the_moved_journal_and_sets_it_aside() {
        let mut claims = Claims::new("take_over_moved");
        let (core, mut sent) = listening().await;
        claims.core = core;
        let node = claims.node("node");
        claims
            .take(&node, &mut claims.given(1, None))
            .await
            .unwrap();
        drop(node);
        let id = Uuid::new_v4();
        claims.upgraded(&unreported(id));
        let node = claims.node("node");
        claims
            .take(&node, &mut claims.given(2, None))
            .await
            .unwrap();
        assert_eq!(sent.try_recv().ok(), Some(json!(id)), "the usage is lost");
        let aside = fs::read_to_string(claims.journal(".before-2")).unwrap_or_default();
        assert!(
            aside.starts_with(&unreported(id)) && !claims.journal("").exists(),
            "the journal of the evicted claim was not set aside at the new place: {aside:?}"
        );
        let folder = node.root.join(format!("{}.before-2", claims.run));
        assert!(
            folder.is_dir(),
            "the folder of the evicted claim was not set aside"
        );
    }

    #[tokio::test]
    async fn a_file_put_at_the_old_place_after_the_move_is_never_read() {
        let mut claims = Claims::new("planted_later");
        let (core, mut sent) = listening().await;
        claims.core = core;
        let node = claims.node("node");
        claims
            .take(&node, &mut claims.given(1, None))
            .await
            .unwrap();
        drop(node);
        let own = Uuid::new_v4();
        claims.upgraded(&unreported(own));
        // The second claim finds the moved journal. The third finds none, because the second set it aside.
        for generation in [2, 3] {
            crate::test_support::write(&claims.old_place(), unreported(Uuid::new_v4()));
            crate::ready(&claims.temp.path().join("node")).unwrap();
            let node = claims.node("node");
            let mut given = claims.given(generation, None);
            claims.take(&node, &mut given).await.unwrap();
        }
        let reported: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        assert_eq!(reported, [json!(own)], "usage was read from the old place");
    }

    #[tokio::test]
    async fn a_run_whose_journal_was_not_moved_is_one_without_a_journal() {
        for left in ["a link", "a folder"] {
            let claims = Claims::new("not_moved");
            let node = claims.node("node");
            let saved = claims.saved(&node, 1).await;
            drop(node);
            // The first start of this version finds something else where the journal was.
            let journals = claims.temp.path().join("node/journals");
            disk::present(fs::remove_dir_all(journals)).unwrap();
            disk::present(fs::remove_file(claims.old_place())).unwrap();
            if left == "a link" {
                let other = claims.temp.path().join("other");
                fs::write(&other, "{\"line\":\"{}\"}\n").unwrap();
                std::os::unix::fs::symlink(&other, claims.old_place()).unwrap();
            } else {
                fs::create_dir(claims.old_place()).unwrap();
            }
            crate::ready(&claims.temp.path().join("node")).unwrap();
            let node = claims.node("node");
            let given = claims.given(2, Some(&saved));
            let before = &mut BTreeSet::new();
            let end = prepare(&claims.core, &node, &given, true, None, 0, before).await;
            assert!(
                matches!(end, Err(Failure::MissingJournal)),
                "{left}: {end:?}"
            );
            let taken = claims.take(&node, &mut claims.given(3, None)).await;
            assert!(
                taken.is_ok_and(|(continued, _)| continued),
                "{left}: the run does not start anew"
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
