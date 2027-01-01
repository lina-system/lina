// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Reuse a private demo credential. Only publish new credentials after a successful bind.
//! Other secrets are only read, from files that are as private.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use lina_api::random_token;

pub struct Token<'a> {
    pub value: String,
    new_file: Option<&'a Path>,
}

impl<'a> Token<'a> {
    pub fn prepare(path: &'a Path) -> Result<Self, String> {
        Self::read(path).map_err(|error| format!("cannot use the file {}: {error}", name(path)))
    }

    fn read(path: &'a Path) -> io::Result<Self> {
        let file = match open_private(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    value: random_token()?,
                    new_file: Some(path),
                });
            }
            Err(error) => return Err(error),
        };
        let mut value = String::new();
        file.take(65).read_to_string(&mut value)?;
        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid demo token"));
        }
        Ok(Self {
            value,
            new_file: None,
        })
    }

    pub fn publish(self) -> Result<(), String> {
        if let Some(path) = self.new_file {
            write_new(path, &self.value, |temp| fs::remove_file(temp))
                .map_err(|error| format!("cannot create the file {}: {error}", name(path)))?;
        }
        Ok(())
    }
}

/// Puts an invitation into a private file, in place of the one from the last start.
pub fn write_invitation(path: &Path, value: &str) -> Result<(), String> {
    let write = || {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        write_new(path, value, |temp| fs::remove_file(temp))
    };
    write().map_err(|error| format!("cannot create the file {}: {error}", name(path)))
}

/// Makes the folder of a file, for the owner alone.
pub fn make_folder(file: &Path) -> io::Result<()> {
    match file.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir),
        None => Ok(()),
    }
}

/// What an error calls a file. It must not show where the owner keeps things.
pub fn name(path: &Path) -> impl Display {
    path.file_name()
        .unwrap_or("(no file name)".as_ref())
        .display()
}

/// The way to the file may have links. Only its owner may have access to it.
fn open_private(path: &Path) -> io::Result<File> {
    // Opening a pipe would wait for a writer.
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("expected a regular token file"));
    }
    let file = File::open(path)?;
    // Of the opened file, so it cannot be swapped after the check.
    let mode = file.metadata()?.mode() & 0o7777;
    if mode & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "expected a private token file, but its permissions {mode:04o} let others use it (use 0600 or 0400)"
        )));
    }
    Ok(file)
}

/// A secret that someone else wrote, without the white space around it.
pub fn read_secret(path: &Path) -> Result<String, String> {
    let read = || {
        let mut value = String::new();
        open_private(path)?.take(4096).read_to_string(&mut value)?;
        match value.trim() {
            "" => Err(io::Error::other("the token file is empty")),
            value if value.contains(char::is_whitespace) => {
                Err(io::Error::other("the token file holds more than a token"))
            }
            value => Ok(value.to_owned()),
        }
    };
    read().map_err(|error| format!("cannot use the file {}: {error}", name(path)))
}

fn write_new(
    path: &Path,
    value: &str,
    remove_temp: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    make_folder(path)?;
    // A concurrent start must never replace a token or read a partial write.
    let temp = path.with_file_name(format!(".lina-{}.tmp", random_token()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        fs::hard_link(&temp, path)
    })();
    if let Err(error) = remove_temp(&temp) {
        eprintln!(
            "warning: cannot remove temporary token file {}: {error}",
            name(&temp)
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_failure_does_not_change_the_publication_result() {
        let dir = std::env::temp_dir().join(random_token().unwrap());
        let path = dir.join("token");
        let value = random_token().unwrap();
        let denied = |_: &Path| Err(io::ErrorKind::PermissionDenied.into());

        let published = write_new(&path, &value, denied);
        assert!(Token::prepare(&path).unwrap().value == value);
        let collision = write_new(&path, &random_token().unwrap(), denied);
        assert!(Token::prepare(&path).unwrap().value == value);
        fs::remove_dir_all(dir).unwrap();

        published.unwrap();
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_secret_may_be_read_only_or_behind_a_link_but_never_open_to_others() {
        let dir = std::env::temp_dir().join(random_token().unwrap());
        fs::create_dir(&dir).unwrap();
        let (file, link) = (dir.join("key"), dir.join("link"));
        fs::write(&file, "test-key\n").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let read = |mode| {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            [&file, &link].map(|path| read_secret(path))
        };
        for mode in [0o600, 0o400, 0o700] {
            assert_eq!(
                read(mode),
                ["test-key", "test-key"].map(|key| Ok(key.into()))
            );
        }
        for mode in [0o644, 0o640, 0o604, 0o440, 0o620, 0o601] {
            for refused in read(mode) {
                assert!(refused.unwrap_err().contains("private"), "{mode:o}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
