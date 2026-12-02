//! `lina-core voice check`: scores an agent's answers against its persona (docs/core/voice.md). Each part is a file of
//! `voice/`; this file runs them in order.

mod checks;
mod guard;
mod scores;
mod set;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use tokio_postgres::Config;

use crate::model::Magpie;
use crate::store::StoreError;

/// What `main` runs a check with: the two folders and what it read of the environment.
pub struct Run {
    /// The set: `persona.md` and `set.json`.
    pub set: PathBuf,
    /// Where the scores are written, made when missing.
    pub output: PathBuf,
    /// The `lina_app` connection string, for the lock and the turns.
    pub dsn: String,
    /// The owner's connection, the only writer of `memory.agents`.
    pub owner: Config,
    pub model: Magpie,
    /// The LINA home, whose MCP servers the turns offer.
    pub home: PathBuf,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error(
        "{} is inside the repository at {}; a voice set and its scores stay outside every repository",
        folder.display(),
        root.display()
    )]
    InRepository { folder: PathBuf, root: PathBuf },
    #[error("could not read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not a voice set", path.display())]
    Set {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the voice set is not valid: {0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Runs the check of `run`. Both folders are judged before anything is read, connected or written.
pub async fn check(run: Run) -> Result<(), VoiceError> {
    guard::outside_repository(&run.set)?;
    guard::outside_repository(&run.output)?;
    let (_persona, _set) = set::read(&run.set)?;
    Ok(())
}
