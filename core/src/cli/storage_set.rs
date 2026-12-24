//! One backup set: `<folder>/<UTC date>/` with its `manifest.json` (docs/core/storage.md). The manifest is written last
//! and says what the set holds, so a restore can tell a whole set from a damaged one and a restored store from another.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Component, Path, PathBuf};

use lina_core::backup::{REPLACED, days};
use lina_core::{forge, goals, large_files};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use super::data_report::Report;
use super::storage_rights::Rights;
use crate::Error;

pub const MANIFEST: &str = "manifest.json";
/// The folder of a set that mirrors `LINA_HOME`.
pub const FILES: &str = "files";
pub const FORMAT: u32 = 1;

/// What of `LINA_HOME` is in a set: the installation, what the person and the agents keep there, and the uploads no
/// commit holds yet. The repositories and the database are in the set in their own form.
const KEPT: [&str; 24] = [
    "env",
    "lina-core",
    "lina-node",
    "lina-telegram",
    "lina-agent-runtime",
    "lina-node.apparmor",
    "lina-server.service",
    "install.sh",
    "install-node.sh",
    "VERSION",
    "app",
    "apps",
    "licenses",
    "skills",
    "store",
    "agents",
    "assets",
    "profiles",
    "person",
    "mcp.json",
    "mcp-tokens",
    "routine-checks",
    "channel-readers-state.json",
    "artifacts",
];
/// What a core makes again or keeps for a while only (docs/core/README.md, Storage). `repos` is the Forge's, and
/// `backups` holds the sets of the install command's upgrades.
const LEFT: [&str; 14] = [
    "backups",
    "desk",
    "engine",
    "forge",
    "kept",
    "large-files",
    "last-panic.json",
    "natives",
    "repos",
    "scratch",
    "status",
    "tmp",
    "tool-results",
    "work",
];
const OBJECTS: [&str; 2] = ["files", "brain"];

#[derive(Deserialize, Serialize)]
pub struct Manifest {
    pub format: u32,
    pub lina: String,
    /// The store's highest migration.
    pub schema: String,
    /// `None` for a store from before it had an id.
    pub installation: Option<Uuid>,
    pub encoding: String,
    pub collate: String,
    pub ctype: String,
    pub database: Report,
    pub rights: Rights,
    pub dump: Payload,
    pub repositories: Vec<Repository>,
    /// An external store keeps its own snapshots, so the set has none of its objects.
    pub large_files_elsewhere: bool,
    pub files: Vec<Entry>,
    /// References that had nothing behind them in the running installation already. `None` when a store older than
    /// this program could not be checked.
    pub lost_before: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Payload {
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize, Serialize)]
pub struct Repository {
    pub name: String,
    pub head: String,
    pub object_format: String,
    pub refs: BTreeMap<String, String>,
    /// `None` for a repository without a commit, which git cannot bundle.
    pub bundle: Option<Payload>,
}

#[derive(Deserialize, Serialize)]
pub struct Entry {
    pub path: String,
    pub mode: u32,
    #[serde(flatten)]
    pub is: Is,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Is {
    Folder,
    Link(PathBuf),
    File(Payload),
}

pub fn read(set: &Path) -> Result<Option<Manifest>, Error> {
    let path = set.join(MANIFEST);
    let text = match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let unreadable = |e: String| Error::Storage(format!("{}: {e}", path.display()));
    // An older format is refused by its number, before a field it lacks is.
    let raw: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| unreadable(e.to_string()))?;
    if raw["format"] != FORMAT {
        return Err(unreadable(format!(
            "format {}, and this program reads format {FORMAT}",
            raw["format"]
        )));
    }
    let manifest: Manifest = serde_json::from_value(raw).map_err(|e| unreadable(e.to_string()))?;
    match manifest.leads_out() {
        Some(name) => Err(unreadable(format!(
            "{name} would be written outside its place"
        ))),
        None => Ok(Some(manifest)),
    }
}

/// Starts the line of a repository that the last set had and that is gone.
const GONE: &str = "repository\t";

/// The repositories a set has with their commits.
fn bundled(repositories: &[Repository]) -> impl Iterator<Item = &str> {
    let with = repositories.iter().filter(|r| r.bundle.is_some());
    with.map(|r| r.name.as_str())
}

/// Whether `new` can take the place of the earlier set in `folder`: it can be restored if that one can, and it lacks no
/// file or repository that one did not lack. A manifest that cannot be read promises nothing.
pub fn covers(new: Option<&Manifest>, folder: &Path) -> bool {
    let Ok(Some(had)) = read(folder) else {
        return true;
    };
    let known = had.lost_before.as_deref().unwrap_or_default();
    new.is_some_and(|new| {
        let (repositories, files): (HashSet<_>, HashSet<_>) = (
            bundled(&new.repositories).collect(),
            new.installed().collect(),
        );
        let no_new_loss = match &new.lost_before {
            Some(lost) => lost.iter().all(|line| known.contains(line)),
            None => had.lost_before.is_none(),
        };
        no_new_loss
            && bundled(&had.repositories).all(|name| repositories.contains(name))
            && had.installed().all(|path| files.contains(path))
    })
}

/// Whether `name` can be a repository of LINA's, and so a part of a path.
pub fn known_repository(name: &str) -> bool {
    [forge::INBOX, forge::BRAIN].contains(&name) || goals::valid_area(name)
}

/// Copies one file and answers what was copied.
fn copy(from: &Path, to: &Path, mode: u32) -> io::Result<Payload> {
    let (mut source, mut target) = (File::open(from)?, File::create(to)?);
    let (mut sum, mut size, mut buffer) = (Sha256::new(), 0, vec![0; 1 << 20]);
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sum.update(&buffer[..n]);
        target.write_all(&buffer[..n])?;
        size += n as u64;
    }
    target.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(Payload {
        size,
        sha256: base16ct::lower::encode_string(&sum.finalize()),
    })
}

pub fn payload(file: &Path) -> io::Result<Payload> {
    let (mut sum, mut source) = (Sha256::new(), File::open(file)?);
    let size = io::copy(&mut source, &mut HashWriter(&mut sum))?;
    Ok(Payload {
        size,
        sha256: base16ct::lower::encode_string(&sum.finalize()),
    })
}

struct HashWriter<'a>(&'a mut Sha256);

impl io::Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An earlier set in the same folder. A file it already holds is linked, not copied, so a daily set of a large store
/// costs what changed that day.
pub struct Earlier {
    folder: PathBuf,
    files: BTreeMap<String, (u32, Payload)>,
    repositories: Vec<String>,
    pub lost: Vec<String>,
}

impl Earlier {
    /// A line for each repository this set had, or named as gone already, that `now` lacks. No repository but the inbox
    /// and those of today's goals has to be there, so nothing else would tell.
    pub fn gone(&self, now: &[Repository]) -> Vec<String> {
        let before = self.lost.iter().filter_map(|line| line.strip_prefix(GONE));
        let had = self.repositories.iter().map(String::as_str).chain(before);
        had.filter(|name| bundled(now).all(|is| is != *name))
            .map(|name| format!("{GONE}{name}"))
            .collect()
    }
}

pub fn earlier(folder: &Path) -> Result<Option<Earlier>, Error> {
    for (_, set, partial) in days(folder)?.into_iter().rev() {
        if partial {
            continue;
        }
        let manifest = read(&set).unwrap_or_else(|error| {
            eprintln!("lina-core: this backup shares no file with a damaged one: {error}");
            None
        });
        if let Some(manifest) = manifest {
            let repositories = bundled(&manifest.repositories).map(str::to_owned).collect();
            let files = manifest.files.into_iter().filter_map(|e| match e.is {
                Is::File(payload) => Some((e.path, (e.mode, payload))),
                Is::Folder | Is::Link(_) => None,
            });
            return Ok(Some(Earlier {
                folder: set.join(FILES),
                files: files.collect(),
                repositories,
                lost: manifest.lost_before.unwrap_or_default(),
            }));
        }
    }
    Ok(None)
}

/// Whether `folder` is in a part of `home` that a set copies: a set there would copy itself without end.
pub fn copies(home: &Path, folder: &Path) -> io::Result<bool> {
    let folder = fs::canonicalize(folder)?;
    Ok(places(home)?.iter().any(|place| {
        folder.starts_with(place)
            || fs::canonicalize(place).is_ok_and(|behind| folder.starts_with(behind))
    }))
}

/// The names in `home`. A Markdown file there is a note of the default agent, whose folder the home itself is.
fn names(home: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(home)?
        .filter_map(|e| e.map(|e| e.file_name().into_string().ok()).transpose())
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn is_note(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e == "md")
}

/// Whether `path` leads to a file or folder that can be read. Nothing else is opened: opening a pipe can wait without end.
fn readable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|found| found.is_file() || found.is_dir())
        && File::open(path).is_ok()
}

/// The parts of `home` a set copies.
fn places(home: &Path) -> io::Result<Vec<PathBuf>> {
    let home = fs::canonicalize(home)?;
    let objects = OBJECTS.map(|bucket| home.join(large_files::FOLDER).join(bucket));
    let notes = names(&home)?.into_iter().filter(|name| is_note(name));
    Ok(KEPT
        .iter()
        .map(|n| home.join(n))
        .chain(notes.map(|n| home.join(n)))
        .chain(objects)
        .collect())
}

/// Mirrors what of `home` a set holds into `into`. A file that goes away meanwhile is left out: whether the database
/// still names it is the check's to say.
pub fn copy_home(
    home: &Path,
    into: &Path,
    objects: bool,
    earlier: Option<&Earlier>,
) -> Result<Vec<Entry>, Error> {
    let mut copy = Copy {
        home,
        places: places(home)?,
        followed: Vec::new(),
        into,
        earlier,
        entries: Vec::new(),
    };
    fs::create_dir_all(into)?;
    let (notes, others): (Vec<_>, Vec<_>) =
        names(home)?.into_iter().partition(|name| is_note(name));
    for name in KEPT {
        copy.top(Path::new(name))?;
    }
    for name in &notes {
        copy.note(Path::new(name))?;
    }
    if objects {
        for bucket in OBJECTS {
            copy.parents(&Path::new(large_files::FOLDER).join(bucket))?;
            copy.top(&Path::new(large_files::FOLDER).join(bucket))?;
        }
    }
    let unknown: Vec<String> = others
        .into_iter()
        .filter(|name| !KEPT.contains(&name.as_str()) && !LEFT.contains(&name.as_str()))
        .collect();
    if !unknown.is_empty() {
        eprintln!(
            "lina-core: not in the backup, because LINA does not know them: {}",
            unknown.join(", ")
        );
    }
    Ok(copy.entries)
}

struct Copy<'a> {
    home: &'a Path,
    places: Vec<PathBuf>,
    /// What the links [`Copy::top`] copied lead to.
    followed: Vec<PathBuf>,
    into: &'a Path,
    earlier: Option<&'a Earlier>,
    entries: Vec<Entry>,
}

impl Copy<'_> {
    fn parents(&mut self, path: &Path) -> Result<(), Error> {
        let parent = path.parent().expect("a bucket is in a folder");
        if self.entries.iter().all(|e| Path::new(&e.path) != parent)
            && self.home.join(path).is_dir()
        {
            self.folder(parent)?;
        }
        Ok(())
    }

    fn folder(&mut self, path: &Path) -> Result<(), Error> {
        let mode = fs::metadata(self.home.join(path))?.permissions().mode() & 0o7777;
        fs::create_dir_all(self.into.join(path))?;
        self.push(path, mode, Is::Folder)
    }

    fn push(&mut self, path: &Path, mode: u32, is: Is) -> Result<(), Error> {
        let name = path.to_str().ok_or_else(|| {
            Error::Storage(format!("{} has a name that is not UTF-8", path.display()))
        })?;
        self.entries.push(Entry {
            path: name.to_owned(),
            mode,
            is,
        });
        Ok(())
    }

    /// Adds a name of `KEPT` or a bucket. One that is a link to another disk is copied as what it leads to: on a new
    /// machine the link alone would lead nowhere.
    fn top(&mut self, path: &Path) -> Result<(), Error> {
        let from = self.home.join(path);
        let Ok(target) = fs::read_link(&from) else {
            return self.add(path);
        };
        let real = fs::canonicalize(&from).map_err(|e| {
            Error::Storage(format!(
                "{} leads to {}, which cannot be read: {e}",
                from.display(),
                target.display()
            ))
        })?;
        if target.is_relative() && self.places.iter().any(|place| real.starts_with(place)) {
            return self.add(path);
        }
        self.followed.push(real);
        self.put(path, &fs::metadata(&from)?)
    }

    /// Adds a note. One that is a link to nothing readable stays that link: unlike a folder of `KEPT`, whose disk may
    /// not be mounted, it must not stop every backup.
    fn note(&mut self, path: &Path) -> Result<(), Error> {
        let from = self.home.join(path);
        match fs::read_link(&from) {
            Ok(target) if !readable(&from) => {
                eprintln!(
                    "lina-core: not in the backup, only the link to it: {} -> {}",
                    from.display(),
                    target.display()
                );
                self.link(path, target)
            }
            _ => self.top(path),
        }
    }

    fn link(&mut self, path: &Path, target: PathBuf) -> Result<(), Error> {
        let mode = fs::symlink_metadata(self.home.join(path))?
            .permissions()
            .mode()
            & 0o7777;
        symlink(&target, self.into.join(path))?;
        self.push(path, mode, Is::Link(target))
    }

    fn add(&mut self, path: &Path) -> Result<(), Error> {
        match self.try_add(path) {
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    fn try_add(&mut self, path: &Path) -> Result<(), Error> {
        let from = self.home.join(path);
        let found = fs::symlink_metadata(&from)?;
        if !found.is_symlink() {
            return self.put(path, &found);
        }
        let target = fs::read_link(&from)?;
        let mut held = self.places.iter().chain(&self.followed);
        if fs::canonicalize(&from).is_ok_and(|real| !held.any(|place| real.starts_with(place))) {
            eprintln!(
                "lina-core: not in the backup, only the link to it: {} -> {}",
                from.display(),
                target.display()
            );
        }
        self.link(path, target)
    }

    fn put(&mut self, path: &Path, found: &fs::Metadata) -> Result<(), Error> {
        let (from, to) = (self.home.join(path), self.into.join(path));
        let mode = found.permissions().mode() & 0o7777;
        if found.is_dir() {
            self.folder(path)?;
            let mut names: Vec<_> = fs::read_dir(&from)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<Result<_, _>>()?;
            names.sort();
            for name in names {
                self.add(&path.join(name))?;
            }
            return Ok(());
        }
        // A socket or a pipe holds nothing to keep.
        if !found.is_file() {
            return Ok(());
        }
        let payload = match self.linked(path, &from, &to, (mode, found.len()))? {
            Some(payload) => payload,
            None => copy(&from, &to, mode)?,
        };
        self.push(path, mode, Is::File(payload))
    }

    /// Links the earlier set's copy when it is the same file and still what that backup read: a copy that went bad on
    /// the backup disk would go bad in every later set. An object of the large-file store is named by its hash, so of
    /// the live file its size is enough.
    fn linked(
        &self,
        path: &Path,
        from: &Path,
        to: &Path,
        (mode, size): (u32, u64),
    ) -> Result<Option<Payload>, Error> {
        let had = self
            .earlier
            .and_then(|e| Some((e, e.files.get(path.to_str()?)?)));
        let Some((earlier, (was, payload))) = had else {
            return Ok(None);
        };
        let kept = earlier.folder.join(path);
        let same = *was == mode
            && payload.size == size
            && (path.starts_with(large_files::FOLDER) || self::payload(from)? == *payload)
            && self::payload(&kept).is_ok_and(|is| is == *payload);
        // Not every disk takes links: then it is copied.
        let linked = same && fs::hard_link(kept, to).is_ok();
        Ok(linked.then(|| payload.clone()))
    }
}

impl Manifest {
    /// The first name in the manifest that a restore would write outside `LINA_HOME` or the repositories' folder, by
    /// itself or through a link of the set.
    fn leads_out(&self) -> Option<&str> {
        let repositories = self.repositories.iter().map(|r| r.name.as_str());
        if let Some(name) = repositories
            .into_iter()
            .find(|name| !known_repository(name))
        {
            return Some(name);
        }
        let mut links = HashSet::new();
        for entry in &self.files {
            let path = Path::new(&entry.path);
            let plain = !entry.path.is_empty()
                && path.components().all(|c| matches!(c, Component::Normal(_)));
            if !plain || path.ancestors().any(|above| links.contains(above)) {
                return Some(&entry.path);
            }
            if matches!(entry.is, Is::Link(_)) {
                links.insert(path);
            }
        }
        None
    }

    /// The files of the installation and the person. Uploads and large files come and go as a matter of course, and
    /// `lost_before` tells of those the store still names.
    fn installed(&self) -> impl Iterator<Item = &Path> {
        let files = self.files.iter().filter(|e| !matches!(e.is, Is::Folder));
        files
            .map(|e| Path::new(&e.path))
            .filter(|p| !p.starts_with(large_files::FOLDER) && !p.starts_with("artifacts"))
    }

    /// Every payload the set should hold and does not, or holds with another size. Reads no contents.
    pub fn missing(&self, set: &Path) -> Vec<String> {
        let bundles = self
            .repositories
            .iter()
            .filter_map(|r| Some((format!("{}.bundle", r.name), r.bundle.as_ref()?)));
        let files = self.files.iter().filter_map(|e| match &e.is {
            Is::File(payload) => Some((format!("{FILES}/{}", e.path), payload)),
            Is::Folder | Is::Link(_) => None,
        });
        [("db.dump".to_owned(), &self.dump)]
            .into_iter()
            .chain(bundles)
            .chain(files)
            .filter(|(path, payload)| {
                !fs::metadata(set.join(path))
                    .is_ok_and(|found| found.is_file() && found.len() == payload.size)
            })
            .map(|(path, _)| path)
            .collect()
    }

    pub fn bytes(&self) -> u64 {
        self.files
            .iter()
            .map(|e| match &e.is {
                Is::File(payload) => payload.size,
                Is::Folder | Is::Link(_) => 0,
            })
            .sum()
    }

    /// Writes the set's files into `home`, each checked against what the backup read.
    pub fn restore_files(&self, set: &Path, home: &Path) -> Result<(), Error> {
        for entry in &self.files {
            let (from, to) = (set.join(FILES).join(&entry.path), home.join(&entry.path));
            match &entry.is {
                Is::Folder => fs::create_dir_all(&to)?,
                Is::Link(target) => symlink(target, &to)?,
                Is::File(payload) => {
                    if copy(&from, &to, entry.mode)? != *payload {
                        return Err(Error::Storage(format!(
                            "{} is damaged: it is not the file the backup read",
                            from.display()
                        )));
                    }
                }
            }
        }
        // Only a folder its owner can write moves to another one, and the restore still moves these.
        self.set_folders(home, 0o700)
    }

    /// Gives every folder its mode and `also` these rights, from the inside out, because a folder can be read-only.
    pub fn set_folders(&self, home: &Path, also: u32) -> Result<(), Error> {
        for entry in self.files.iter().rev() {
            if matches!(entry.is, Is::Folder) {
                fs::set_permissions(
                    home.join(&entry.path),
                    fs::Permissions::from_mode(entry.mode | also),
                )?;
            }
        }
        Ok(())
    }
}

/// `lina-core storage list <folder>`.
pub fn list(folder: &Path) -> Result<(), Error> {
    for (day, set, partial) in days(folder)? {
        let manifest = if partial { Ok(None) } else { read(&set) };
        let holds = match manifest {
            _ if partial => "unfinished: this backup stopped before its end".to_owned(),
            Err(error) => format!("not restorable: {error}"),
            Ok(Some(m)) => match m.missing(&set).as_slice() {
                [] => format!(
                    "{}: {} rows, {} repositories, {} files of {} bytes, taken {} by lina-core {}",
                    match m.lost_before.as_deref().unwrap_or_default() {
                        [] => "whole".to_owned(),
                        lost => format!(
                            "whole but for {} {} that were already lost",
                            lost.len(),
                            if lost.iter().any(|line| line.starts_with(GONE)) {
                                "files or repositories"
                            } else {
                                "files"
                            }
                        ),
                    },
                    m.database.rows(),
                    m.repositories.len(),
                    m.files.len(),
                    m.bytes(),
                    m.database.taken_at(),
                    m.lina
                ),
                gone => format!("not restorable: {} of its files are gone", gone.len()),
            },
            Ok(None) if set.join("db.dump").is_file() => {
                "database and repositories only: restore it by hand".to_owned()
            }
            Ok(None) => "Desk repositories only: its database is past its 30 days".to_owned(),
        };
        // An earlier set of a day that was kept has its own name to restore it by.
        let kept = set.extension().is_some_and(|e| !partial && e != REPLACED);
        match set.file_name().filter(|_| kept) {
            Some(name) => println!("{}\t{holds}", name.display()),
            None => println!("{day}\t{holds}"),
        }
    }
    Ok(())
}
