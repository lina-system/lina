//! Language runtimes installed outside [`WORKER_PATH`] that a worker and its command check may start by name
//! (lina#1788). The node looks up a fixed list of names on its own `PATH`. A run gets links to the programs found and
//! read access to their own files, never a folder of the node's `PATH`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use lina_core::wire::pump::WORKER_PATH;

use crate::folder::Folder;
use crate::owner::find_on_path;

const APPROVED: [&str; 5] = ["node", "npm", "npx", "bun", "python3"];

#[derive(Debug, Default)]
pub struct Runtimes {
    programs: Vec<(&'static str, PathBuf)>,
    /// The programs and the library folders they were installed with.
    pub readable: Vec<PathBuf>,
}

impl Runtimes {
    pub fn installed(private: &[PathBuf]) -> Self {
        Self::on(&env::var_os("PATH").unwrap_or_default(), private)
    }

    /// Leaves out a runtime whose files hold one of the `private` folders: Landlock cannot take back a folder beneath
    /// one it allows.
    pub fn on(path: &OsStr, private: &[PathBuf]) -> Self {
        let mut found = Self::default();
        for name in APPROVED {
            if find_on_path(OsStr::new(WORKER_PATH), name, Path::new("")).is_some() {
                continue;
            }
            let Some(program) = find_on_path(path, name, Path::new("")) else {
                continue;
            };
            let files = files(&program);
            if private
                .iter()
                .any(|p| files.iter().any(|f| p.starts_with(f)))
            {
                continue;
            }
            found.programs.push((name, program));
            found.readable.extend(files);
        }
        found
    }

    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }

    pub fn link(&self, bin: &Path) -> io::Result<()> {
        fs::create_dir_all(bin)?;
        for (name, program) in &self.programs {
            let link = bin.join(name);
            match fs::remove_file(&link) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => symlink(program, link)?,
            }
        }
        Ok(())
    }
}

/// What `program` needs of its installation. npm is a script inside a `node_modules` folder; the others are a program
/// in `bin` beside `lib`.
fn files(program: &Path) -> Vec<PathBuf> {
    let modules = program.ancestors().filter(|p| p.ends_with("node_modules"));
    if let Some(modules) = modules.last() {
        return vec![modules.to_owned()];
    }
    let mut files = vec![program.to_owned()];
    if let Some(prefix) = program
        .parent()
        .filter(|p| p.ends_with("bin"))
        .and_then(Path::parent)
    {
        files.extend(
            ["lib", "lib64"]
                .map(|d| prefix.join(d))
                .into_iter()
                .filter(|d| d.is_dir()),
        );
    }
    files
}

pub fn path_with(bin: &Path) -> io::Result<OsString> {
    env::join_paths(
        [bin.to_owned()]
            .into_iter()
            .chain(env::split_paths(WORKER_PATH)),
    )
    .map_err(io::Error::other)
}

/// The node folder, which holds the node's token, and the home, which holds the machine user's keys.
/// The node folder holds `tasks/<task>`, as `Folder::open` lays it out.
pub fn private(folder: &Folder) -> Vec<PathBuf> {
    folder
        .root
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .into_iter()
        .chain(env::var_os("HOME").map(PathBuf::from))
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, script, write};

    #[test]
    fn only_approved_names_are_linked_and_an_absent_runtime_is_left_out() {
        let dir = TempDir::new("runtimes");
        let root = fs::canonicalize(dir.path()).unwrap();
        let (install, host, run) = (root.join("opt/bun"), root.join("host"), root.join("run"));
        write(&install.join("lib/core"), "x");
        fs::create_dir_all(install.join("bin")).unwrap();
        fs::create_dir_all(&host).unwrap();
        script(&install.join("bin"), "bun", "#!/bin/sh\n");
        script(&host, "orchard-tool", "#!/bin/sh\n");
        symlink(install.join("bin/bun"), host.join("bun")).unwrap();

        let found = Runtimes::on(host.as_os_str(), &[]);
        assert_eq!(
            found.readable,
            [install.join("bin/bun"), install.join("lib")]
        );
        found.link(&run).unwrap();
        found.link(&run).unwrap();
        let linked: Vec<_> = fs::read_dir(&run)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(linked, ["bun"]);

        assert!(Runtimes::on(root.join("empty").as_os_str(), &[]).is_empty());
        assert!(Runtimes::on(host.as_os_str(), &[install.join("lib/node")]).is_empty());
    }
}
