//! In-memory per-conversation shell variables given by the person (reset on restart; locks never cross awaits).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

#[derive(Clone, Default)]
pub struct Shells {
    given: Arc<Mutex<HashMap<Uuid, BTreeMap<String, String>>>>,
    declined: Arc<Mutex<HashSet<(Uuid, String)>>>,
}

impl Shells {
    fn given_map(&self) -> MutexGuard<'_, HashMap<Uuid, BTreeMap<String, String>>> {
        self.given.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn declined_set(&self) -> MutexGuard<'_, HashSet<(Uuid, String)>> {
        self.declined.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn given(&self, conversation: Uuid) -> BTreeMap<String, String> {
        self.given_map()
            .get(&conversation)
            .cloned()
            .unwrap_or_default()
    }

    /// Only person-given values count; core's own env is invisible to engine commands.
    pub(crate) fn has(&self, conversation: Uuid, name: &str) -> bool {
        self.given_map()
            .get(&conversation)
            .and_then(|g| g.get(name))
            .is_some_and(|v| !v.is_empty())
    }

    pub fn decline(&self, conversation: Uuid, name: &str) {
        self.declined_set().insert((conversation, name.to_owned()));
    }

    pub(crate) fn declined(&self, conversation: Uuid, name: &str) -> bool {
        self.declined_set()
            .contains(&(conversation, name.to_owned()))
    }

    pub fn set(&self, conversation: Uuid, name: &str, value: &str) {
        self.given_map()
            .entry(conversation)
            .or_default()
            .insert(name.to_owned(), value.to_owned());
    }
}
