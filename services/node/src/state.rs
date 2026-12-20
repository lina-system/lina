use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::{Error, State, folder::Dir};

const NAME: &str = "state.json";

pub(super) fn open(folder: &Path) -> io::Result<File> {
    let file = Dir::open(folder, "")?.open_file(NAME)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("state.json must be a regular file"));
    }
    Ok(file)
}

/// Reserve a private sibling while the one-use code is still valid.
pub(super) struct Pending<'a> {
    folder: &'a Path,
    path: PathBuf,
    file: File,
    installed: bool,
}

impl<'a> Pending<'a> {
    pub(super) fn create(folder: &'a Path) -> io::Result<Self> {
        fs::create_dir_all(folder)?;
        if let Err(error) = open(folder)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let path = folder.join(format!(".state-{}.tmp", Uuid::new_v4()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&path)?;
        Ok(Self {
            folder,
            path,
            file,
            installed: false,
        })
    }

    pub(super) fn install(mut self, state: &State) -> Result<(), Error> {
        let bytes = serde_json::to_vec(state)?;
        self.file.write_all(&bytes).map_err(Error::Save)?;
        self.file.sync_all().map_err(Error::Save)?;
        fs::rename(&self.path, self.folder.join(NAME)).map_err(Error::Save)?;
        self.installed = true;
        let sync = || File::open(self.folder)?.sync_all();
        sync().or_else(|_| sync()).map_err(Error::Sync)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.installed
            && let Err(error) = fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("lina-node: could not remove temporary state: {error}");
        }
    }
}
