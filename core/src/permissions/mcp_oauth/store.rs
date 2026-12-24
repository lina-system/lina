//! File-based atomic `0600` OAuth grant store keyed by unique `grant_id` per `GrantKey`.
//! Credentials resolve only through core-selected grant bindings, never by normalizing server names.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ending::Ended;
use super::proxy::now_epoch_secs;

/// Opaque, unique grant identifier assigned by core.
pub type GrantId = Uuid;

/// Identifies one MCP OAuth grant without lossy name normalization.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GrantKey {
    pub agent: String,
    pub route: String,
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) registration: Option<Uuid>,
}

impl GrantKey {
    pub fn new(
        agent: impl Into<String>,
        route: impl Into<String>,
        account: impl Into<String>,
    ) -> Self {
        Self {
            agent: agent.into(),
            route: route.into(),
            account: account.into(),
            registration: None,
        }
    }
}

/// Access/refresh token pair stored together with its generation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPair {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// Persisted OAuth grant bound to a single `grant_id` and `GrantKey`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantRecord {
    pub grant_id: GrantId,
    pub key: GrantKey,
    pub upstream_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// Where the provider takes a revocation; None when it offered no address the core may ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// The flow that signed this account in. A refresh keeps it and a new sign-in replaces it, unlike `generation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<Uuid>,
    pub generation: u64,
    pub tokens: TokenPair,
    pub active: bool,
    /// Set while the account's last sign-in is ended and no new one replaced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
}

impl GrantRecord {
    /// Whether both sign-ins were made as the same client of the same provider. A provider that takes back one of the
    /// two can end the other with it.
    pub(crate) fn same_client(&self, other: &Self) -> bool {
        self.client_id.is_some()
            && self.token_endpoint.is_some()
            && (&self.client_id, &self.token_endpoint) == (&other.client_id, &other.token_endpoint)
    }
}

/// A grant that was signed out, with its generation since then. A later sign-in has a higher one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedOut {
    pub grant: GrantId,
    pub generation: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct GrantIndex {
    entries: Vec<IndexEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct IndexEntry {
    key: GrantKey,
    grant_id: GrantId,
}

/// Optional test seam invoked after writing/syncing the `0600` sibling file and before atomic rename.
pub type WriteHook = Box<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// Coordinates atomic `0600` persistence for MCP OAuth grants under `<LINA_HOME>/mcp-tokens/grants/`.
pub struct GrantStore {
    pub(super) registry: Option<crate::services::mcp::Registry>,
    grants_dir: PathBuf,
    index_lock: Mutex<()>,
    write_hook: Mutex<Option<WriteHook>>,
}

/// Whether the owner switched this entry of `mcp.json` off: no turn gets it and no one signs in to it.
pub(crate) fn switched_off(entry: &serde_json::Value) -> bool {
    entry["disabled"] == true || entry["enabled"] == false
}

pub(crate) enum Source {
    File,
    Chat(Uuid, serde_json::Value),
    Disabled,
}

impl GrantStore {
    pub(crate) async fn source(
        &self,
        agent: &str,
        route: &str,
    ) -> Result<Source, crate::store::StoreError> {
        match &self.registry {
            Some(registry) => registry.source(agent, route).await,
            None => Ok(Source::File),
        }
    }

    pub(super) async fn recover(&self) -> io::Result<()> {
        for entry in self.read_index_locked()?.entries {
            let key = entry.key;
            let Some(id) = key.registration else { continue };
            let record = match self.get_by_id(entry.grant_id) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                // It grants nothing while it cannot be read, so it must not keep the core from starting.
                Err(error) => {
                    eprintln!(
                        "lina-core: mcp server '{}' of agent '{}' is broken: its saved sign-in cannot be read: {error}",
                        key.route, key.agent
                    );
                    continue;
                }
            };
            if !record.active || record.key != key {
                continue;
            }
            let source = self
                .source(&key.agent, &key.route)
                .await
                .map_err(io::Error::other)?;
            if !matches!(source,Source::Chat(current,_) if current==id) {
                self.revoke(entry.grant_id)?;
            }
        }
        Ok(())
    }

    pub fn new(home: PathBuf) -> Self {
        Self {
            registry: None,
            grants_dir: home.join("mcp-tokens").join("grants"),
            index_lock: Mutex::new(()),
            write_hook: Mutex::new(None),
        }
    }

    pub(super) async fn config(&self, key: &GrantKey) -> Option<serde_json::Value> {
        match self.source(&key.agent, &key.route).await.ok()? {
            Source::Chat(id, data) => return (Some(id) == key.registration).then_some(data),
            Source::File if key.registration.is_none() => (),
            _ => return None,
        }
        self.manual(&key.route)
    }

    pub(crate) fn manual_file(&self) -> io::Result<serde_json::Value> {
        let path = self
            .grants_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("mcp.json");
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok(serde_json::json!({"mcpServers":{}}))
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn manual(&self, route: &str) -> Option<serde_json::Value> {
        let file = self.manual_file().ok()?;
        let item = file.get("mcpServers")?.get(route)?;
        (item["auth"] == "oauth" && !switched_off(item) && item.get("command").is_none())
            .then(|| item.clone())
    }
    pub(super) async fn active_config(&self, record: &GrantRecord) -> Option<serde_json::Value> {
        self.config(&record.key).await.filter(|c| {
            c["url"] == record.upstream_url
                && c["account"].as_str().unwrap_or("default") == record.key.account
        })
    }
    pub(super) async fn enabled(&self, record: &GrantRecord) -> bool {
        self.active_config(record).await.is_some()
    }

    pub fn grants_dir(&self) -> &Path {
        &self.grants_dir
    }

    /// Installs a hook run right before `fs::rename` so tests can simulate a failed commit before rename.
    pub fn set_write_hook(&self, hook: Option<WriteHook>) {
        *self.write_hook.lock().expect("write_hook lock") = hook;
    }

    /// Returns the existing `grant_id` for `key`, or allocates and persists a new unique `grant_id`.
    pub fn ensure_grant_id(&self, key: &GrantKey) -> io::Result<GrantId> {
        let _guard = self.index_lock.lock().expect("index lock");
        let mut index = self.read_index_locked()?;
        if let Some(existing) = index.entries.iter().find(|e| &e.key == key) {
            return Ok(existing.grant_id);
        }
        let grant_id = Uuid::new_v4();
        index.entries.push(IndexEntry {
            key: key.clone(),
            grant_id,
        });
        self.write_index_locked(&index)?;
        Ok(grant_id)
    }

    /// Looks up the `grant_id` for `key` without creating one.
    pub fn find_grant_id(&self, key: &GrantKey) -> io::Result<Option<GrantId>> {
        let _guard = self.index_lock.lock().expect("index lock");
        let index = self.read_index_locked()?;
        Ok(index
            .entries
            .iter()
            .find(|e| &e.key == key)
            .map(|e| e.grant_id))
    }

    /// The IDs of all grants with such a key, also of an account whose first sign-in has not ended.
    pub(crate) fn members(
        &self,
        such: impl Fn(&GrantKey) -> bool,
    ) -> io::Result<BTreeMap<GrantId, GrantKey>> {
        let _guard = self.index_lock.lock().expect("index lock");
        let index = self.read_index_locked()?;
        Ok(index
            .entries
            .into_iter()
            .filter(|entry| such(&entry.key))
            .map(|entry| (entry.grant_id, entry.key))
            .collect())
    }

    pub fn get_by_id(&self, grant_id: GrantId) -> io::Result<Option<GrantRecord>> {
        let path = self.grant_path(grant_id);
        match fs::read_to_string(&path) {
            // Serde error messages can quote tokens, so report only the line number.
            Ok(text) => serde_json::from_str::<GrantRecord>(&text)
                .map(Some)
                .map_err(|e| {
                    let message = format!("not valid at line {}", e.line());
                    io::Error::new(io::ErrorKind::InvalidData, message)
                }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Loads a grant by its `GrantKey` via the core index binding.
    pub fn get_by_key(&self, key: &GrantKey) -> io::Result<Option<GrantRecord>> {
        let Some(grant_id) = self.find_grant_id(key)? else {
            return Ok(None);
        };
        let Some(record) = self.get_by_id(grant_id)? else {
            return Ok(None);
        };
        if record.key != *key || record.grant_id != grant_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "grant file key does not match bound GrantKey",
            ));
        }
        Ok(Some(record))
    }

    /// Lists all active grants currently stored.
    pub fn list_grants(&self) -> io::Result<BTreeMap<GrantKey, GrantRecord>> {
        let _guard = self.index_lock.lock().expect("index lock");
        let index = self.read_index_locked()?;
        let mut out = BTreeMap::new();
        for entry in index.entries {
            if let Some(record) = self.get_by_id(entry.grant_id)?
                && record.key == entry.key
            {
                out.insert(entry.key, record);
            }
        }
        Ok(out)
    }

    /// Atomically commits a grant record (token pair + generation) under its `grant_id`.
    /// Uses a private `0600` sibling file, fsyncs it, renames it, and fsyncs the directory.
    pub fn commit(&self, record: &GrantRecord) -> io::Result<()> {
        {
            let _guard = self.index_lock.lock().expect("index lock");
            let mut index = self.read_index_locked()?;
            if let Some(other) = index
                .entries
                .iter()
                .find(|e| e.grant_id == record.grant_id && e.key != record.key)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "grant_id {} is bound to a different account ({}/{}/{})",
                        record.grant_id, other.key.agent, other.key.route, other.key.account
                    ),
                ));
            }
            if !index.entries.iter().any(|e| e.key == record.key) {
                index.entries.push(IndexEntry {
                    key: record.key.clone(),
                    grant_id: record.grant_id,
                });
                self.write_index_locked(&index)?;
            } else if let Some(entry) = index.entries.iter().find(|e| e.key == record.key)
                && entry.grant_id != record.grant_id
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "GrantKey is already bound to a different grant_id",
                ));
            }
        }

        self.write(record)
    }

    /// Proves that a grant as large as `record` can be stored now, and leaves the stored one alone. The trial file holds
    /// only spaces, so one that a crash leaves behind is neither a grant nor a credential.
    pub(super) fn check_writable(&self, record: &GrantRecord) -> io::Result<()> {
        let trial = vec![b' '; serde_json::to_vec_pretty(record)?.len()];
        fs::remove_file(self.write_sibling(&self.grant_path(record.grant_id), &trial, true)?)
    }

    /// The stored grant, or an empty inactive one for an account whose first sign-in has not ended.
    pub(super) fn known(&self, grant_id: GrantId) -> io::Result<Option<GrantRecord>> {
        if let Some(record) = self.get_by_id(grant_id)? {
            return Ok(Some(record));
        }
        let _guard = self.index_lock.lock().expect("index lock");
        let index = self.read_index_locked()?;
        let entry = index.entries.into_iter().find(|e| e.grant_id == grant_id);
        Ok(entry.map(|entry| GrantRecord {
            grant_id,
            key: entry.key,
            upstream_url: String::new(),
            token_endpoint: None,
            revocation_endpoint: None,
            client_id: None,
            client_secret: None,
            sign_in: None,
            generation: 0,
            tokens: TokenPair {
                access_token: String::new(),
                refresh_token: None,
                expires_at: None,
            },
            active: false,
            ended: None,
        }))
    }

    /// Marks a grant inactive on disk so it cannot be reused after restart. An account that is not signed in yet gets
    /// an inactive grant too, so a first sign-in that ends later finds that it was signed out.
    pub fn revoke(&self, grant_id: GrantId) -> io::Result<bool> {
        Ok(self.end(grant_id, Uuid::new_v4())?.is_some())
    }

    /// [`Self::revoke`] as part of the ending `id`. Returns the grant as it is stored then. One that was not active
    /// keeps the ending it has.
    pub(super) fn end(&self, grant_id: GrantId, id: Uuid) -> io::Result<Option<GrantRecord>> {
        let Some(record) = self.known(grant_id)? else {
            return Ok(None);
        };
        self.empty(record, id, 0).map(Some)
    }

    /// Every grant that is signed out, and which files could not be read: a damaged one hides no other.
    pub(crate) fn signed_out(&self) -> (Vec<SignedOut>, Vec<String>) {
        let (mut found, mut unread) = (Vec::new(), Vec::new());
        // Only the kind of an error: its text can quote the file.
        let mut failed = |path: &Path, e: &io::Error| {
            unread.push(format!("{}: {}", path.display(), e.kind()));
        };
        let entries = match fs::read_dir(&self.grants_dir) {
            Ok(entries) => entries,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    failed(&self.grants_dir, &e);
                }
                return (found, unread);
            }
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(e) => {
                    failed(&self.grants_dir, &e);
                    continue;
                }
            };
            let Some(grant) = path
                .file_name()
                .and_then(|name| name.to_str()?.strip_suffix(".json")?.parse().ok())
            else {
                continue;
            };
            match self.get_by_id(grant) {
                Ok(Some(record)) if !record.active => found.push(SignedOut {
                    grant,
                    generation: record.generation,
                }),
                Ok(_) => {}
                Err(e) => failed(&path, &e),
            }
        }
        found.sort_by_key(|one| one.grant);
        unread.sort();
        (found, unread)
    }

    /// Signs these grants out again in files from before that. One that was signed in once more since has a higher
    /// generation and stays. Answers how many were signed in.
    pub(crate) fn sign_out_again(&self, ended: &[SignedOut]) -> io::Result<u64> {
        let mut count = 0;
        for one in ended {
            // `known`, as in `revoke`: the account may have been signed out before its first sign-in ended.
            let record = match self.known(one.grant) {
                // No server can use a grant it cannot read.
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    eprintln!(
                        "lina-core: a sign-in that was ended is damaged: {}",
                        one.grant
                    );
                    continue;
                }
                read => read?,
            };
            if let Some(record) = record
                && record.generation <= one.generation
                && (record.active || record.generation < one.generation)
            {
                count += u64::from(record.active);
                self.empty(record, Uuid::new_v4(), one.generation)?;
            }
        }
        Ok(count)
    }

    /// Empties the grant. Its generation is then higher than before and at least `generation`, so the next sign-in is
    /// above every earlier end of this grant. An active one is ended as part of the ending `id`.
    fn empty(&self, mut record: GrantRecord, id: Uuid, generation: u64) -> io::Result<GrantRecord> {
        if record.active {
            record.ended = Some(Ended {
                id,
                at: now_epoch_secs(),
                access_expires_at: record.tokens.expires_at,
                revoke: None,
                check: None,
            });
        }
        record.active = false;
        record.client_secret = None;
        record.generation = record.generation.saturating_add(1).max(generation);
        record.tokens = TokenPair {
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
        };
        self.write(&record)?;
        Ok(record)
    }

    /// Changes what is kept of the ending `id` of the sign-in `old`. A grant that was signed in again since then stays
    /// as it is, also when that sign-in has ended as part of the same ending.
    pub(super) fn amend(
        &self,
        id: Uuid,
        old: &GrantRecord,
        change: impl FnOnce(&mut Ended),
    ) -> io::Result<()> {
        let stored = self.get_by_id(old.grant_id)?;
        let Some(mut record) = stored.filter(|r| !r.active && r.sign_in == old.sign_in) else {
            return Ok(());
        };
        let Some(ended) = record.ended.as_mut().filter(|ended| ended.id == id) else {
            return Ok(());
        };
        let before = ended.clone();
        change(ended);
        if *ended == before {
            return Ok(());
        }
        self.write(&record)
    }

    fn write(&self, record: &GrantRecord) -> io::Result<()> {
        let payload = serde_json::to_vec_pretty(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.atomic_write_0600(&self.grant_path(record.grant_id), &payload)
    }

    fn grant_path(&self, grant_id: GrantId) -> PathBuf {
        self.grants_dir.join(format!("{grant_id}.json"))
    }

    fn index_path(&self) -> PathBuf {
        self.grants_dir.join("index.json")
    }

    fn read_index_locked(&self) -> io::Result<GrantIndex> {
        let path = self.index_path();
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<GrantIndex>(&text)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(GrantIndex::default()),
            Err(err) => Err(err),
        }
    }

    fn write_index_locked(&self, index: &GrantIndex) -> io::Result<()> {
        let payload = serde_json::to_vec_pretty(index)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.atomic_write_0600_no_hook(&self.index_path(), &payload)
    }

    fn atomic_write_0600(&self, dest: &Path, bytes: &[u8]) -> io::Result<()> {
        self.write_sibling_then_rename(dest, bytes, true)
    }

    fn atomic_write_0600_no_hook(&self, dest: &Path, bytes: &[u8]) -> io::Result<()> {
        self.write_sibling_then_rename(dest, bytes, false)
    }

    fn write_sibling_then_rename(
        &self,
        dest: &Path,
        bytes: &[u8],
        run_hook: bool,
    ) -> io::Result<()> {
        let tmp_path = self.write_sibling(dest, bytes, run_hook)?;
        let renamed = fs::rename(&tmp_path, dest).and_then(|()| sync_dir(&self.grants_dir));
        if renamed.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        renamed
    }

    /// Writes and syncs a private file next to `dest` and returns its path.
    fn write_sibling(&self, dest: &Path, bytes: &[u8], run_hook: bool) -> io::Result<PathBuf> {
        ensure_private_dir(&self.grants_dir)?;
        let file_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("grant");
        let tmp_path = self
            .grants_dir
            .join(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));

        let write_result = (|| -> io::Result<()> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);

            if run_hook
                && let Some(hook) = self.write_hook.lock().expect("write_hook lock").as_ref()
            {
                hook(&tmp_path)?;
            }
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result.map(|()| tmp_path)
    }
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    let handle = File::open(dir)?;
    handle.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(label: &str) -> (PathBuf, GrantStore) {
        let dir = std::env::temp_dir().join(format!(
            "lina-mcp-oauth-store-{label}-{}",
            Uuid::new_v4().simple()
        ));
        (dir.clone(), GrantStore::new(dir))
    }

    #[test]
    fn failed_write_before_rename_keeps_prior_pair_intact() {
        let (dir, store) = temp_store("atomic");
        let key = GrantKey::new("alpha", "mail", "work");
        let grant_id = store.ensure_grant_id(&key).unwrap();
        let initial = GrantRecord {
            grant_id,
            key: key.clone(),
            upstream_url: "https://mcp.example.test/mail".into(),
            token_endpoint: Some("https://auth.example.test/token".into()),
            revocation_endpoint: None,
            client_id: Some("cid".into()),
            client_secret: None,
            sign_in: None,
            generation: 1,
            tokens: TokenPair {
                access_token: "acc-gen-1".into(),
                refresh_token: Some("ref-gen-1".into()),
                expires_at: None,
            },
            active: true,
            ended: None,
        };
        store.commit(&initial).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.grant_path(grant_id))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        store.set_write_hook(Some(Box::new(|_| {
            Err(io::Error::other("simulated disk failure before rename"))
        })));

        let mut next = initial.clone();
        next.generation = 2;
        next.tokens.access_token = "acc-gen-2".into();
        next.tokens.refresh_token = Some("ref-gen-2".into());
        assert!(store.commit(&next).is_err());

        let loaded = store.get_by_id(grant_id).unwrap().unwrap();
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.tokens.access_token, "acc-gen-1");
        assert_eq!(loaded.tokens.refresh_token.as_deref(), Some("ref-gen-1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_storage_check_writes_a_private_trial_and_leaves_the_folder_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        let (dir, store) = temp_store("trial");
        let key = GrantKey::new("alpha", "mail", "work");
        let record = GrantRecord {
            grant_id: store.ensure_grant_id(&key).unwrap(),
            key,
            upstream_url: "https://mcp.example.test/mail".into(),
            token_endpoint: None,
            revocation_endpoint: None,
            client_id: None,
            client_secret: None,
            sign_in: None,
            generation: 1,
            tokens: TokenPair {
                access_token: "sample-access".into(),
                refresh_token: Some("sample-refresh".into()),
                expires_at: None,
            },
            active: true,
            ended: None,
        };
        store.commit(&record).unwrap();
        let files = || {
            fs::read_dir(store.grants_dir())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|path| (path.clone(), fs::read(path).unwrap()))
                .collect::<BTreeMap<_, _>>()
        };
        let before = files();
        let trials = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&trials);
        store.set_write_hook(Some(Box::new(move |path: &Path| {
            let mode = fs::metadata(path)?.permissions().mode() & 0o777;
            let parent = path.parent().unwrap().to_owned();
            seen.lock().unwrap().push((parent, mode, fs::read(path)?));
            Ok(())
        })));
        store.check_writable(&record).unwrap();
        assert!(files() == before);
        store.set_write_hook(Some(Box::new(|_| Err(io::Error::other("disk full")))));
        assert!(store.check_writable(&record).is_err());
        assert!(files() == before);

        let trials = trials.lock().unwrap();
        let [(parent, mode, bytes)] = trials.as_slice() else {
            panic!("one check writes one trial");
        };
        assert_eq!((parent.as_path(), *mode), (store.grants_dir(), 0o600));
        assert_eq!(
            bytes.len(),
            before[&store.grant_path(record.grant_id)].len()
        );
        assert!(serde_json::from_slice::<GrantRecord>(bytes).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_normalized_names_and_multi_account_stay_isolated() {
        let (dir, store) = temp_store("isolated");
        let k1 = GrantKey::new("alpha", "my mail", "personal");
        let k2 = GrantKey::new("alpha", "my_mail", "personal");
        let k3 = GrantKey::new("alpha", "my mail", "work");

        let id1 = store.ensure_grant_id(&k1).unwrap();
        let id2 = store.ensure_grant_id(&k2).unwrap();
        let id3 = store.ensure_grant_id(&k3).unwrap();
        assert_ne!(id1, id2);
        assert_ne!(id1, id3);
        assert_ne!(id2, id3);

        for (id, key, tok) in [
            (id1, &k1, "tok-1"),
            (id2, &k2, "tok-2"),
            (id3, &k3, "tok-3"),
        ] {
            store
                .commit(&GrantRecord {
                    grant_id: id,
                    key: key.clone(),
                    upstream_url: "https://mcp.example.test/mail".into(),
                    token_endpoint: None,
                    revocation_endpoint: None,
                    client_id: None,
                    client_secret: None,
                    sign_in: None,
                    generation: 1,
                    tokens: TokenPair {
                        access_token: tok.into(),
                        refresh_token: None,
                        expires_at: None,
                    },
                    active: true,
                    ended: None,
                })
                .unwrap();
        }

        let mut rotated = store.get_by_key(&k1).unwrap().unwrap();
        rotated.generation = 2;
        rotated.tokens.access_token = "tok-1-rotated".into();
        store.commit(&rotated).unwrap();

        assert_eq!(store.get_by_key(&k1).unwrap().unwrap().generation, 2);
        assert_eq!(store.get_by_key(&k2).unwrap().unwrap().generation, 1);
        assert_eq!(store.get_by_key(&k3).unwrap().unwrap().generation, 1);
        assert_eq!(
            store.get_by_key(&k2).unwrap().unwrap().tokens.access_token,
            "tok-2"
        );
        assert_eq!(
            store.get_by_key(&k3).unwrap().unwrap().tokens.access_token,
            "tok-3"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
