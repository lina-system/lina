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

/// What an error calls a file. It must not show where the owner keeps things.
pub fn name(path: &Path) -> impl Display {
    path.file_name()
        .unwrap_or("(no file name)".as_ref())
        .display()
}

fn open_private(path: &Path) -> io::Result<File> {
    let entry = fs::symlink_metadata(path)?;
    if !entry.is_file() {
        return Err(io::Error::other("expected a regular token file"));
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if (entry.dev(), entry.ino()) != (meta.dev(), meta.ino()) || meta.mode() & 0o7777 != 0o600 {
        return Err(io::Error::other("expected a private token file (0600)"));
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
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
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
}
