//! What the person withdrew, kept beside the backups (docs/core/storage.md). A backup cannot know what was forgotten,
//! left out or revoked after it was taken, so the folder that holds the backups holds these ids too, and a restore
//! applies them again before anyone can read the restored store. It holds ids, digests, the names and paths of forgotten
//! pages, the names of the details LINA was told not to keep, the keys of rooms and messages, the names of tool servers and
//! of the messengers that are read, and spending limits, never the text of anything or a token, and only its owner can
//! read it.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Days, NaiveDate, Utc};
use deadpool_postgres::ClientWrapper;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::IsolationLevel;
use uuid::Uuid;

use super::backup;
use crate::channels::intake::{self, Room};
use crate::goals::browser_profiles;
use crate::goals::spend::lowered;
use crate::memory::exclusion::{self, Excluded};
use crate::memory::forget::ForgetError;
pub use crate::memory::forget::withdrawn::Brain;
use crate::memory::forget::withdrawn::{self, Forgotten};
use crate::permissions::withdrawn::{self as access, Revoked, SignedOut, revoke_again, revoked};
use crate::permissions::{PairingId, passkey};
use crate::platform::nodes::withdrawn::{self as nodes, Nodes};
pub use crate::settings::switches::settings_at;
use crate::settings::switches::{self, Switches};
use crate::store::{StoreError, Transaction};
use crate::world::agent;

pub const FILE: &str = "withdrawals.json";
const LOCK: &str = ".withdrawals.lock";
const FORMAT: u32 = 1;
/// A list that holds exclusions. A program that knows only [`FORMAT`] would pass over them, so it has to refuse the list.
const WITH_EXCLUSIONS: u32 = 2;

const INSTALLATION: &str = "SELECT installation_id, copy_id FROM public.installation";
/// Every sequence, so a restored store gives no new row an id that a withdrawal, or a row it lost, already had.
const SEQUENCES: &str =
    "SELECT format('%I.%I', schemaname, sequencename), last_value FROM pg_catalog.pg_sequences
    WHERE last_value IS NOT NULL ORDER BY 1";
const ADVANCE: &str = "SELECT setval(s.oid::regclass, $2) FROM pg_catalog.pg_class AS s
    JOIN pg_catalog.pg_sequences AS q ON to_regclass(format('%I.%I', q.schemaname, q.sequencename)) = s.oid
    WHERE s.oid = to_regclass($1) AND s.relkind = 'S' AND coalesce(q.last_value, 0) < $2";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{FILE}: {0}")]
    File(#[from] io::Error),
    #[error("{FILE} cannot be read: {0}")]
    Unreadable(String),
    #[error(
        "{FILE} has format {0} and this program reads up to format {WITH_EXCLUSIONS}: use a newer lina-core"
    )]
    Format(u64),
    #[error("{0} holds the backups of another installation")]
    OtherInstallation(String),
    #[error("a withdrawal could not be applied again: {0}")]
    Refused(String),
}

impl From<tokio_postgres::Error> for Error {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<ForgetError> for Error {
    fn from(error: ForgetError) -> Self {
        match error {
            ForgetError::Refused { message, .. } | ForgetError::Repo(message) => {
                Self::Refused(message)
            }
            ForgetError::Store(error) => Self::Store(error),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Withdrawals {
    format: u32,
    pub installation: Uuid,
    /// The copy of the installation that wrote here last. A restored store is another one.
    pub copy: Uuid,
    /// The store's clock when it was last read: a withdrawal after this is not in here.
    #[serde(with = "rfc3339")]
    pub through: DateTime<Utc>,
    sequences: BTreeMap<String, i64>,
    pub forgotten: Vec<Forgotten>,
    #[serde(default)]
    pub excluded: Vec<Excluded>,
    pub left_out: Vec<Room>,
    pub revoked: Revoked,
    pub nodes: Nodes,
    /// The tool servers taken off an agent's list, each with the time.
    #[serde(default)]
    agent_servers: Vec<Value>,
    /// The newest approved spending allowance of each service and the newest limits, each with the time.
    #[serde(default)]
    spending: Vec<Value>,
    /// Which messengers, mailboxes and calendars are read, and what starts work by itself.
    #[serde(default)]
    switches: Option<Switches>,
}

/// The folder's list while it is brought up to date. No other writer gets in meanwhile. Only [`open`] and
/// [`Beside::write`] use the disk, and only [`Beside::gather`] the store, so the core can wait for each on its own.
pub(super) struct Beside {
    folder: PathBuf,
    kept: Option<Withdrawals>,
    oldest_dump: Option<NaiveDate>,
    _lock: File,
}

/// chrono is built without serde here.
mod rfc3339 {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(at: &DateTime<Utc>, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&at.to_rfc3339())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<DateTime<Utc>, D::Error> {
        String::deserialize(from)?.parse().map_err(D::Error::custom)
    }
}

/// What to do about [`Applied::no_passkey_left`].
pub const NO_PASSKEY_LEFT: &str = "approvals need a passkey and this store has none, so none can be given: run `lina-core passkey off`, then add a passkey and turn the check on again";

/// How many withdrawals a restored store lacked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub forgotten: usize,
    /// Exclusions made or released.
    pub excluded: u64,
    pub left_out: usize,
    pub revoked: u64,
    /// Approvals need a passkey and the store has none.
    pub no_passkey_left: bool,
}

pub fn read(folder: &Path) -> Result<Option<Withdrawals>, Error> {
    let text = match fs::read_to_string(folder.join(FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Err(Error::Unreadable(e.to_string()));
        }
        other => other?,
    };
    let unreadable = |e: serde_json::Error| Error::Unreadable(e.to_string());
    let json: Value = serde_json::from_str(&text).map_err(unreadable)?;
    // First, because another format can lack what this one reads.
    if let Some(format) = json["format"].as_u64()
        && !(u64::from(FORMAT)..=u64::from(WITH_EXCLUSIONS)).contains(&format)
    {
        return Err(Error::Format(format));
    }
    Ok(Some(serde_json::from_value(json).map_err(unreadable)?))
}

/// Brings the folder's withdrawals up to the store's. One that only the folder knows stays, because a store restored
/// by hand from an earlier backup lacks it. What every dump in the folder already holds is dropped.
/// `home` is the `LINA_HOME` of that store.
pub async fn sync(
    client: &mut ClientWrapper,
    folder: &Path,
    home: &Path,
) -> Result<Withdrawals, Error> {
    let beside = open(folder)?;
    let (signed_out, unread) = access::signed_out(home);
    let now = beside.gather(client, signed_out).await?;
    beside.write(&now)?;
    report_unread(&unread);
    Ok(now)
}

pub(super) fn report_unread(files: &[String]) {
    for file in files {
        eprintln!("lina-core: whether this sign-in was ended is not known: {file}");
    }
}

/// Read the store only after this: of two writers, the later one then always knows what the earlier one wrote.
pub(super) fn open(folder: &Path) -> Result<Beside, Error> {
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(folder.join(LOCK))?;
    lock.lock()?;
    Ok(Beside {
        folder: folder.to_owned(),
        kept: read(folder)?,
        oldest_dump: backup::oldest_dump(folder)?,
        _lock: lock,
    })
}

impl Beside {
    /// `signed_out` is from the files of `LINA_HOME`, read before the transaction.
    pub(super) async fn gather(
        &self,
        client: &mut ClientWrapper,
        signed_out: Vec<SignedOut>,
    ) -> Result<Withdrawals, Error> {
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await?;
        let store = tx.query_one(INSTALLATION, &[]).await?;
        let installation: Uuid = store.get(0);
        if let Some(kept) = &self.kept
            && kept.installation != installation
        {
            return Err(Error::OtherInstallation(self.folder.display().to_string()));
        }
        let through: SystemTime = tx.query_one("SELECT now()", &[]).await?.get(0);
        let through = DateTime::<Utc>::from(through);
        // A withdrawal is dated by the start of its transaction, which a dump can miss although it is later.
        let since = self
            .oldest_dump
            .map_or(through, |day| {
                day.and_time(chrono::NaiveTime::MIN).and_utc()
            })
            .min(through)
            - Days::new(1);
        let mut now = Withdrawals {
            format: FORMAT,
            installation,
            copy: store.get(1),
            through,
            sequences: tx
                .query(SEQUENCES, &[])
                .await?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect(),
            forgotten: withdrawn::ledger(&tx, since.into()).await?,
            excluded: exclusion::all(&tx).await?,
            left_out: intake::all_left_out(&tx).await?,
            revoked: revoked(&tx, since.into(), signed_out).await?,
            nodes: nodes::withdrawn(&tx).await?,
            agent_servers: agent::servers_off(
                &tx,
                self.kept
                    .as_ref()
                    .map_or_else(Vec::new, |k| k.agent_servers.clone()),
            )
            .await?,
            spending: lowered::newest(
                &tx,
                self.kept
                    .as_ref()
                    .map_or_else(Vec::new, |k| k.spending.clone()),
            )
            .await?,
            switches: Some(
                switches::switches(&tx, self.kept.as_ref().and_then(|k| k.switches.clone()))
                    .await?,
            ),
        };
        if let Some(kept) = self.kept.clone() {
            now.keep(&tx, kept, since).await?;
        }
        if !now.excluded.is_empty() {
            now.format = WITH_EXCLUSIONS;
        }
        tx.commit().await?;
        Ok(now)
    }

    pub(super) fn write(self, now: &Withdrawals) -> Result<(), Error> {
        let partial = self.folder.join(format!("{FILE}.partial"));
        let mut json = serde_json::to_vec_pretty(now).map_err(io::Error::other)?;
        json.push(b'\n');
        match fs::remove_file(&partial) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        file.write_all(&json)?;
        backup::sync(&file)?;
        fs::rename(&partial, self.folder.join(FILE))?;
        // Without this a power loss can bring the earlier list back.
        Ok(backup::sync(&File::open(&self.folder)?)?)
    }
}

/// A value that differs whenever the store has a withdrawal the last look had not.
pub async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let forgotten = withdrawn::mark(tx).await?;
    let excluded = exclusion::mark(tx).await?;
    let rooms = intake::all_left_out(tx).await?.len();
    let access = access::mark(tx).await?;
    let nodes = nodes::mark(tx).await?;
    let servers = agent::servers_mark(tx).await?;
    let spending = lowered::mark(tx).await?;
    let settings = switches::mark(tx).await?;
    Ok(format!(
        "{forgotten} {excluded} {rooms} {access} {nodes} {servers} {spending} {settings}"
    ))
}

/// Whether the withdrawal made at `at` can be missing from a dump of the folder.
fn recent(at: &Value, since: DateTime<Utc>) -> bool {
    at.as_str()
        .and_then(|at| at.parse::<DateTime<Utc>>().ok())
        .is_none_or(|at| at >= since)
}

fn union<T: PartialEq>(into: &mut Vec<T>, from: Vec<T>) {
    for one in from {
        if !into.contains(&one) {
            into.push(one);
        }
    }
}

impl Withdrawals {
    async fn keep(
        &mut self,
        tx: &Transaction<'_>,
        kept: Withdrawals,
        since: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        for (name, value) in kept.sequences {
            let now = self.sequences.entry(name).or_insert(value);
            *now = value.max(*now);
        }
        for entry in kept.forgotten {
            if recent(&entry.row["forgotten_at"], since) && !withdrawn::held(tx, &entry).await? {
                self.forgotten.push(entry);
            }
        }
        exclusion::keep(&mut self.excluded, kept.excluded);
        union(&mut self.left_out, kept.left_out);
        union(&mut self.revoked.pairings, kept.revoked.pairings);
        union(&mut self.revoked.passkeys, kept.revoked.passkeys);
        union(&mut self.revoked.desk_grants, kept.revoked.desk_grants);
        union(
            &mut self.revoked.mcp_registrations,
            kept.revoked.mcp_registrations,
        );
        let mut approvals = kept.revoked.approvals;
        approvals.retain(|one| recent(&one["ended_at"], since));
        union(&mut self.revoked.approvals, approvals);
        let writes = access::writes_kept(tx, kept.revoked.writes).await?;
        self.revoked.writes.extend(writes);
        access::keep_signed_out(&mut self.revoked.signed_out, kept.revoked.signed_out);
        union(&mut self.nodes.removed, kept.nodes.removed);
        union(&mut self.nodes.tokens_sha256, kept.nodes.tokens_sha256);
        Ok(())
    }

    /// Whether the list says what may be read and what starts work by itself. One of an older program does not.
    pub fn knows_switches(&self) -> bool {
        self.switches.is_some()
    }

    /// Ends in the restored files of `home` the sign-ins that were ended since. Answers how many.
    pub fn sign_out(&self, home: &Path) -> Result<u64, Error> {
        access::sign_out_again(home, &self.revoked)
            .map_err(|e| Error::Refused(format!("the sign-in to a tool server: {e}")))
    }

    /// Applies to a restored store what it lacks, all of it or nothing. `client` is the store owner's connection. A
    /// Brain repository that was put back still has to drop what the store lists as pending. `settings_at` is what
    /// [`settings_at`] answered before the store was migrated.
    pub async fn apply(
        &self,
        client: &mut ClientWrapper,
        brain: Brain,
        settings_at: f64,
    ) -> Result<Applied, Error> {
        let tx = client.transaction().await?;
        for (name, last) in &self.sequences {
            tx.execute(ADVANCE, &[name, last]).await?;
        }
        browser_profiles::renumber(&tx).await?;
        let forgotten = withdrawn::replay(&tx, &self.forgotten, brain).await?;
        let excluded = exclusion::again(&tx, &self.excluded).await?;
        let mut left_out = 0;
        for room in &self.left_out {
            left_out += usize::from(intake::leave_out_again(&tx, room).await?);
        }
        let switched_off = match &self.switches {
            Some(known) => switches::switch_off_again(&tx, known, settings_at).await?,
            None => 0,
        };
        let revoked = revoke_again(&tx, &self.revoked).await?
            + nodes::withdraw_again(&tx, &self.nodes).await?
            + agent::servers_off_again(&tx, &self.agent_servers).await?
            + lowered::lower_again(&tx, &self.spending).await?
            + switched_off;
        // Also of a device that was removed before the backup already.
        for pairing in &self.revoked.pairings {
            crate::push::push_remove_pairing(&tx, PairingId(*pairing)).await?;
        }
        let no_passkey_left = passkey::none_left(&tx).await?;
        tx.commit().await?;
        Ok(Applied {
            forgotten,
            excluded,
            left_out,
            revoked,
            no_passkey_left,
        })
    }
}
