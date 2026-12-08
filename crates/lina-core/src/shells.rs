//! The shell of each conversation, in the core's memory: where the core's own terminal left it between two commands,
//! and the values the person gave the conversation for a skill's variables, which the commands of a turn on the engine
//! get (crate::wire::frame::CommandEnv). Apart from the terminal tool, so the engine's path does not depend on it.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

use crate::tools::terminal::env;

/// Where a conversation's shell stands between two commands.
#[derive(Clone)]
pub(crate) struct Shell {
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(OsString, OsString)>,
}

/// The shell of each conversation that ran a command, and the values the person gave it for a skill's variables.
/// Process memory: a restart forgets both. The locks are never held across an await.
#[derive(Clone, Default)]
pub struct Shells {
    shells: Arc<Mutex<HashMap<Uuid, Shell>>>,
    /// What a command the engine runs for the conversation gets in its environment, and nothing else of the core's.
    given: Arc<Mutex<HashMap<Uuid, BTreeMap<String, String>>>>,
}

impl Shell {
    /// The shell of a conversation that ran no command yet.
    pub(crate) fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            env: env::scrubbed(std::env::vars_os()),
        }
    }
}

impl Shells {
    pub(crate) fn map(&self) -> MutexGuard<'_, HashMap<Uuid, Shell>> {
        self.shells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn given_map(&self) -> MutexGuard<'_, HashMap<Uuid, BTreeMap<String, String>>> {
        self.given.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The values the person gave the conversation for a skill's variables, by name.
    pub fn given(&self, conversation: Uuid) -> BTreeMap<String, String> {
        self.given_map()
            .get(&conversation)
            .cloned()
            .unwrap_or_default()
    }

    /// Whether the conversation's next command would see `name` with a value.
    pub(crate) fn has(&self, conversation: Uuid, name: &str) -> bool {
        let set = |env: &[(OsString, OsString)]| {
            env.iter()
                .any(|(key, value)| key == name && !value.is_empty())
        };
        match self.map().get(&conversation) {
            Some(shell) => set(&shell.env),
            None => set(&env::scrubbed(std::env::vars_os())),
        }
    }

    /// Exports `name` into the conversation's shell, which starts at `start` when the conversation has none yet.
    pub(crate) fn export(&self, conversation: Uuid, start: PathBuf, name: &str, value: &str) {
        let mut map = self.map();
        let shell = map.entry(conversation).or_insert_with(|| Shell::new(start));
        shell.env.retain(|(key, _)| key != name);
        shell.env.push((name.into(), value.into()));
        drop(map);
        self.given_map()
            .entry(conversation)
            .or_default()
            .insert(name.to_owned(), value.to_owned());
    }

    /// Sets `name` in the conversation's shell from the person's answer to a secret question's to-do, which comes with
    /// no command and so no folder: a shell this starts has none, and its first command starts where any first one does.
    pub fn set(&self, conversation: Uuid, name: &str, value: &str) {
        self.export(conversation, PathBuf::new(), name, value);
    }
}
