//! The `.env` files Python loads at launch (`hermes_cli/env_loader.py`).
//!
//! The entry reads names from the process environment before Python starts. Python then loads
//! these files, and a line in one of them can give such a name another value. Each step that reads
//! a name scans the files for it with its own list, and hands off when one may set it.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::env::Env;
use crate::home::root_of_profile;
use crate::{absent, python_space, read_regular};

/// The managed scope when `HERMES_MANAGED_DIR` names none (`hermes_cli/managed_scope.py`).
const DEFAULT_MANAGED_DIR: &str = "/etc/hermes";

/// Where Python finds the `.env` files that do not belong to a home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    /// The source tree the handoff runs. Python loads its `.env` as the project layer.
    pub checkout: PathBuf,
    /// The managed scope, when it exists. Python loads its `.env` last.
    pub managed: Option<PathBuf>,
}

impl Sources {
    /// `None` when the checkout is unknown, or the entry cannot tell where the managed scope is.
    pub fn of(checkout: Option<&Path>, env: &Env) -> Option<Self> {
        Some(Self {
            checkout: checkout?.to_owned(),
            managed: managed_dir(env)?,
        })
    }
}

/// `get_managed_dir`: a non-empty `HERMES_MANAGED_DIR`, else `/etc/hermes` outside a test run,
/// and only when the directory exists. `None` when the entry cannot tell.
fn managed_dir(env: &Env) -> Option<Option<PathBuf>> {
    let candidate = match stripped(env, "HERMES_MANAGED_DIR")? {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ if env.get("PYTEST_CURRENT_TEST").is_some() => return Some(None),
        _ => PathBuf::from(DEFAULT_MANAGED_DIR),
    };
    match fs::metadata(&candidate) {
        Ok(meta) => Some(meta.is_dir().then_some(candidate)),
        Err(error) if absent(&error) => Some(None),
        Err(_) => None,
    }
}

/// A variable as Python's `os.environ.get(name, "").strip()` sees it, `None` when it is not
/// UTF-8.
fn stripped<'e>(env: &'e Env, name: &str) -> Option<Option<&'e str>> {
    let value = env.text(name).ok()?;
    Some(value.map(|value| value.trim_matches(python_space)))
}

/// Whether a `.env` file Python may load for `home` can set one of `names`, or the entry cannot
/// tell.
pub fn may_set(home: &Path, env: &Env, sources: &Sources, names: &[&str]) -> bool {
    layers(home, env, sources).is_none_or(|layers| layers.iter().any(|path| names_in(path, names)))
}

/// The home's `.env` and `.op.env`, the project `.env` and the managed `.env`. Python's first
/// config read can come before the profile switch, under the launch home, so that home's files
/// count too: the root of a profile, or the `HERMES_HOME` the process was started with.
fn layers(home: &Path, env: &Env, sources: &Sources) -> Option<Vec<PathBuf>> {
    let mut homes = vec![home.to_owned()];
    homes.extend(root_of_profile(home).map(Path::to_owned));
    if let Some(launch) = stripped(env, "HERMES_HOME")?.filter(|launch| !launch.is_empty()) {
        if launch.contains('$') || launch.starts_with('~') {
            return None;
        }
        homes.push(PathBuf::from(launch));
    }
    let mut layers: Vec<PathBuf> = homes
        .iter()
        .flat_map(|home| [home.join(".env"), home.join(".op.env")])
        .collect();
    layers.push(sources.checkout.join(".env"));
    layers.extend(sources.managed.as_ref().map(|dir| dir.join(".env")));
    Some(layers)
}

/// Whether the file at `path` may set one of `names`, or cannot be scanned. Python decodes it as
/// UTF-8 or Latin-1, where a name is the same bytes, but it first rewrites a UTF-16 file and drops
/// NUL bytes, which could reveal a name the bytes do not show.
fn names_in(path: &Path, names: &[&str]) -> bool {
    let bytes = match read_regular(path) {
        Ok(bytes) => bytes,
        Err(error) => return error.kind() != ErrorKind::NotFound,
    };
    bytes.contains(&0)
        || bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || names.iter().any(|name| names_variable(&bytes, name))
}

/// Whether `name` occurs as a whole word that is not a `$name` or `${name}` reference. A dotenv
/// key is always such a word, so this finds every line that may set `name`.
fn names_variable(text: &[u8], name: &str) -> bool {
    let name = name.as_bytes();
    let is_name_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    text.windows(name.len()).enumerate().any(|(at, window)| {
        window == name
            && (at == 0 || !(is_name_byte(text[at - 1]) || matches!(text[at - 1], b'$' | b'{')))
            && text
                .get(at + name.len())
                .is_none_or(|&byte| !is_name_byte(byte))
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    #[test]
    fn sources_are_unknown_without_a_checkout_or_a_readable_managed_dir() {
        let checkout = Path::new("/checkout");
        assert_eq!(Sources::of(None, &Env::default()), None);
        let not_utf8 = OsString::from_vec(b"/m\xffd".to_vec());
        let env: Env = [("HERMES_MANAGED_DIR", not_utf8)].into_iter().collect();
        assert_eq!(Sources::of(Some(checkout), &env), None);
    }

    #[test]
    fn a_test_run_has_no_default_managed_scope() {
        let env: Env = [("PYTEST_CURRENT_TEST", "t")].into_iter().collect();
        let sources = Sources::of(Some(Path::new("/checkout")), &env).unwrap();
        assert_eq!(sources.managed, None);
    }
}
