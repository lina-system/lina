//! What each conversation's commands are given, in the core's memory: the values the person gave the conversation for a
//! skill's variables, or chose not to give, which the commands of a turn on the engine get
//! (crate::wire::frame::CommandEnv).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

/// The values the person gave each conversation for a skill's variables. Process memory: a restart forgets all of it.
/// The locks are never held across an await.
#[derive(Clone, Default)]
pub struct Shells {
    /// What a command the engine runs for the conversation gets in its environment, and nothing else of the core's.
    given: Arc<Mutex<HashMap<Uuid, BTreeMap<String, String>>>>,
    /// The variables the person chose to give no value for, by conversation.
    declined: Arc<Mutex<HashSet<(Uuid, String)>>>,
}

impl Shells {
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

    /// Sets `name` to the value the person gave: the commands of a turn on the engine get it.
    pub fn set(&self, conversation: Uuid, name: &str, value: &str) {
        self.given_map()
            .entry(conversation)
            .or_default()
            .insert(name.to_owned(), value.to_owned());
    }
}
