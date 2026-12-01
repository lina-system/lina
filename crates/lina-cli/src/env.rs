use std::collections::HashMap;
use std::ffi::{OsStr, OsString};

/// The process environment as the invocation received it.
#[derive(Clone, Debug, Default)]
pub struct Env(HashMap<OsString, OsString>);

impl Env {
    pub fn from_process() -> Self {
        Self(std::env::vars_os().collect())
    }

    pub fn get(&self, name: &str) -> Option<&OsStr> {
        self.0.get(OsStr::new(name)).map(OsString::as_os_str)
    }

    /// A variable as text. Python reads a value that is not UTF-8 with escapes the entry does not
    /// copy, so such a value is `Err`.
    pub fn text(&self, name: &str) -> Result<Option<&str>, NotUtf8> {
        self.get(name)
            .map(|value| value.to_str().ok_or(NotUtf8))
            .transpose()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotUtf8;

impl<K: Into<OsString>, V: Into<OsString>> FromIterator<(K, V)> for Env {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(pairs: I) -> Self {
        Self(
            pairs
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        )
    }
}
