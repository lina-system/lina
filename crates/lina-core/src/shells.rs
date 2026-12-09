//! The shell of each conversation, in the core's memory: where the core's own terminal left it between two commands,
//! and the values the person gave the conversation for a skill's variables, or chose not to give, which the commands of a turn on the engine
//! get (crate::wire::frame::CommandEnv). Apart from the terminal tool, so the engine's path does not depend on it.

use std::collections::{BTreeMap, HashMap, HashSet};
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
/// Process memory: a restart forgets all of it. The locks are never held across an await.
#[derive(Clone, Default)]
pub struct Shells {
    shells: Arc<Mutex<HashMap<Uuid, Shell>>>,
    /// What a command the engine runs for the conversation gets in its environment, and nothing else of the core's.
    given: Arc<Mutex<HashMap<Uuid, BTreeMap<String, String>>>>,
    /// The variables the person chose to give no value for, by conversation.
    declined: Arc<Mutex<HashSet<(Uuid, String)>>>,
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

    fn declined_set(&self) -> MutexGuard<'_, HashSet<(Uuid, String)>> {
        self.declined.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The values the person gave the conversation for a skill's variables, by name.
    pub fn given(&self, conversation: Uuid) -> BTreeMap<String, String> {
        self.given_map()
            .get(&conversation)
            .cloned()
            .unwrap_or_default()
    }

    /// Whether the person gave the conversation a value for `name`: what a command the engine runs gets, so a variable
    /// set only in the core's own environment, which no such command sees, counts as unset.
    pub(crate) fn has(&self, conversation: Uuid, name: &str) -> bool {
        self.given_map()
            .get(&conversation)
            .and_then(|given| given.get(name))
            .is_some_and(|value| !value.is_empty())
    }

    /// Notes that the person chose to give the conversation no value for `name`, so a skill that needs it is not asked
    /// for it again until the core restarts.
    pub fn decline(&self, conversation: Uuid, name: &str) {
        self.declined_set().insert((conversation, name.to_owned()));
    }

    /// Whether the person chose to give no value for `name` (see [`Shells::decline`]).
    pub(crate) fn declined(&self, conversation: Uuid, name: &str) -> bool {
        self.declined_set()
            .contains(&(conversation, name.to_owned()))
    }

    /// Sets `name` to the value the person gave: the commands of a turn on the engine get it, and so does the core's
    /// own terminal, in the conversation's shell. An answer comes with no command and so no folder: a shell this starts
    /// has none, and its first command starts where any first one does.
    pub fn set(&self, conversation: Uuid, name: &str, value: &str) {
        let mut map = self.map();
        let shell = map
            .entry(conversation)
            .or_insert_with(|| Shell::new(PathBuf::new()));
        shell.env.retain(|(key, _)| key != name);
        shell.env.push((name.into(), value.into()));
        drop(map);
        self.given_map()
            .entry(conversation)
            .or_default()
            .insert(name.to_owned(), value.to_owned());
    }
}
