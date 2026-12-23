use super::{Claim, RunId};
use crate::nodes::MachineId;
use crate::store::{StoreError, Transaction};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Nonce, Payload},
};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use uuid::Uuid;

pub const DIGEST: &str = "x-lina-end-digest";
pub const OUTCOME: &str = "x-lina-end-outcome";
pub const UNKNOWN: &str = "end report: outcome unknown";

pub struct Key(Aes256Gcm);
impl Key {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let file = dir.join(".end-report-key");
        if !file.try_exists()? {
            let temp = dir.join(format!(".key-{}", Uuid::new_v4()));
            let mut key = [0; 32];
            getrandom::fill(&mut key)
                .map_err(|_| io::Error::other("end report key unavailable"))?;
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&temp)?;
            f.write_all(&key)?;
            f.sync_all()?;
            let linked = fs::hard_link(&temp, &file);
            fs::remove_file(temp)?;
            if let Err(err) = linked
                && err.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(err);
            }
            fs::File::open(dir)?.sync_all()?;
        }
        let key = fs::read(file)?;
        Ok(Self(
            Aes256Gcm::new_from_slice(&key)
                .map_err(|_| io::Error::other("invalid end report key"))?,
        ))
    }
    pub fn seal(&self, id: &str, body: &[u8]) -> io::Result<Vec<u8>> {
        let mut nonce = Nonce::<Aes256Gcm>::default();
        getrandom::fill(&mut nonce)
            .map_err(|_| io::Error::other("end report nonce unavailable"))?;
        let mut bytes = nonce.to_vec();
        bytes.extend(
            self.0
                .encrypt(
                    &nonce,
                    Payload {
                        msg: body,
                        aad: id.as_bytes(),
                    },
                )
                .map_err(|_| io::Error::other("could not seal end report"))?,
        );
        Ok(bytes)
    }
    pub fn read(&self, id: &str, bytes: &[u8]) -> io::Result<Vec<u8>> {
        let (iv, msg) = bytes
            .split_at_checked(12)
            .ok_or_else(|| io::Error::other("short end report"))?;
        let mut nonce = Nonce::<Aes256Gcm>::default();
        nonce.copy_from_slice(iv);
        self.0
            .decrypt(
                &nonce,
                Payload {
                    msg,
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| io::Error::other("unreadable end report"))
    }
}

pub(crate) enum Receipt {
    Legacy,
    Registered,
    Pending,
    Recorded,
    Unknown,
    Conflict,
    Stale,
}
/// Whether a report still counts when it arrives after the lease.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Late {
    Refused,
    /// It names no pushed commit, so it counts for any run but one of a code task.
    UnlessCode,
    Counts,
}
pub(crate) struct Identity {
    pub run: RunId,
    pub machine: MachineId,
    pub claim: Claim,
    pub digest: String,
}
impl Identity {
    pub fn binding(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.run.0, self.machine.0, self.claim.0, self.digest
        )
    }
    pub async fn receive(
        &self,
        tx: &Transaction<'_>,
        payload: Option<&[u8]>,
        registered: bool,
        late: Late,
    ) -> Result<Receipt, StoreError> {
        super::lock(tx).await?;
        let (r, n, c) = (self.run.0, self.machine.0, self.claim.0);
        let prior=tx.query_opt("SELECT node_id,digest,state FROM goals.end_reports WHERE run_id=$1 AND claim=$2 FOR UPDATE",&[&r,&c]).await?;
        if let Some(row) = prior {
            if row.get::<_, Uuid>(0) != n {
                return Ok(Receipt::Stale);
            }
            if row.get::<_, &str>(1) != self.digest {
                return Ok(Receipt::Conflict);
            }
            return Ok(match row.get::<_, &str>(2) {
                "recorded" => Receipt::Recorded,
                "unknown" => Receipt::Unknown,
                "pending" => Receipt::Pending,
                _ => Receipt::Stale,
            });
        }
        let Some(payload) = payload else {
            return Ok(if registered {
                Receipt::Stale
            } else {
                Receipt::Legacy
            });
        };
        // The claim is the fence. After the lease it still takes finished work. Another late report may only tell that
        // the core was away, so it is refused and lease recovery queues the run again.
        let inserted=tx.execute("INSERT INTO goals.end_reports(run_id,node_id,claim,generation,digest,payload,state)
            SELECT run_id,node_id,claim,claim_generation,$4,$5,'pending' FROM goals.runs
            WHERE run_id=$1 AND node_id=$2 AND claim=$3 AND state='running' AND start_accepted
              AND (lease_until>clock_timestamp() OR $6
                OR ($7 AND EXISTS (SELECT FROM goals.tasks t WHERE t.task_id=runs.task_id AND t.kind<>'code')))
            FOR UPDATE",
            &[&r,&n,&c,&self.digest,&payload,&(late==Late::Counts),&(late==Late::UnlessCode)]).await?;
        Ok(if inserted == 1 {
            Receipt::Registered
        } else {
            Receipt::Stale
        })
    }
    pub async fn finish(&self, tx: &Transaction<'_>, unknown: bool) -> Result<(), StoreError> {
        let (state, reason) = if unknown {
            ("unknown", Some(UNKNOWN))
        } else {
            ("recorded", None)
        };
        tx.execute("UPDATE goals.end_reports SET state=$3, reason=$4, payload=CASE WHEN $3='unknown' THEN payload END WHERE run_id=$1 AND claim=$2 AND state='pending'", &[&self.run.0,&self.claim.0,&state,&reason]).await?;
        Ok(())
    }
}
