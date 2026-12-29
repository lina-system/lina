// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Reuse a private demo credential. Only publish new credentials after a successful bind.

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
        Self::read(path).map_err(|error| format!("cannot use {}: {error}", path.display()))
    }

    fn read(path: &'a Path) -> io::Result<Self> {
        let entry = match fs::symlink_metadata(path) {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    value: random_token()?,
                    new_file: Some(path),
                });
            }
            Err(error) => return Err(error),
        };
        if !entry.is_file() {
            return Err(io::Error::other("expected a regular token file"));
        }
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if (entry.dev(), entry.ino()) != (meta.dev(), meta.ino()) || meta.mode() & 0o7777 != 0o600 {
            return Err(io::Error::other("expected a private token file (0600)"));
        }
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
            write_new(path, &self.value)
                .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        }
        Ok(())
    }
}

fn write_new(path: &Path, value: &str) -> io::Result<()> {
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
    let cleanup = fs::remove_file(temp);
    result.and(cleanup)
}
