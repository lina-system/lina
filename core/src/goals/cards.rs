//! Cards on the owner's list, written in the caller's transaction.

use super::{EndedBy, NewTodo, OpenedBy, Revision, TodoId};
use crate::store::{AgentId, StoreError, Transaction};

const LINKING: &str = "linking";
const QUESTION: &str = "Which of these accounts are the same person?";

/// What a notice about the backups says, each kind under its own key.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Backup {
    /// Backups fail or are overdue.
    Fails,
    /// They fail because the folder is another copy's of this server. It takes the place of [`Self::Fails`].
    OtherCopy,
    /// A backup is good, and files the store names were gone before it.
    Lost,
}

impl Backup {
    fn key(self) -> &'static str {
        match self {
            Self::Fails | Self::OtherCopy => "backup:",
            Self::Lost => "backup-lost:",
        }
    }

    fn fix(self) -> &'static str {
        match self {
            Self::Fails => {
                "Check that the folder is there and has room, then run `lina-core storage backup` once with the \
                 settings of the server's `env`, `LINA_HOME` among them."
            }
            Self::OtherCopy => {
                "Choose another folder with `lina-core storage schedule <folder>`. Only if that copy is gone for good, \
                 run `lina-core storage backup` into this folder once: that replaces its set of today."
            }
            Self::Lost => {
                "Look for them in an earlier backup (`lina-core storage list`) and copy them back. A repository is there \
                 as `<name>.bundle`. A Brain put back this way has again what you forgot since that backup, and to forget it \
                 again mostly does nothing: delete the file or the line in the repository itself. Its Git history keeps it. \
                 `lina-core storage restore` repeats those forgets by itself. Each backup keeps its files for 30 days at \
                 most."
            }
        }
    }
}

pub(crate) async fn keeper(tx: &Transaction<'_>) -> Result<Option<AgentId>, StoreError> {
    Ok(super::person(tx).await?.lina_agent.map(AgentId::new))
}

pub(crate) async fn identity(tx: &Transaction<'_>) -> Result<Option<TodoId>, StoreError> {
    Ok(super::todos_raised(tx, LINKING).await?.first().copied())
}

pub(crate) async fn open_identity(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    material: &str,
) -> Result<(), StoreError> {
    let new = NewTodo {
        goal: None,
        task: None,
        what: QUESTION,
        why: "",
        recommend: "",
        material,
        once_key: Some(LINKING),
        options: &[],
        due: None,
        judgement: false,
        held: true,
        opened_by: OpenedBy::Agent,
    };
    super::todo_open(tx, keeper, new).await?;
    Ok(())
}

pub(crate) async fn update_identity(
    tx: &Transaction<'_>,
    todo: TodoId,
    remaining: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(material) = remaining {
        let revision = Revision {
            what: QUESTION,
            why: "",
            recommend: "",
            material,
            options: &[],
        };
        super::todo_revise(tx, todo, revision).await?;
    } else {
        super::todo_close(tx, todo, None, EndedBy::Person, None).await?;
    }
    Ok(())
}

/// The notice of a kind that is open, or else the last one.
const LAST_BACKUP: &str =
    "SELECT FROM (SELECT once_key FROM goals.todos WHERE starts_with(once_key, $2)
    ORDER BY state = 'open' DESC, created_at DESC LIMIT 1) AS last WHERE once_key = $1";

/// Tells the person about the backups, once until the `case` changes, in place of an open notice of that kind about
/// another one. Answers whether it is new.
pub(crate) async fn open_backup(
    tx: &Transaction<'_>,
    kind: Backup,
    case: &str,
    what: &str,
    why: &str,
) -> Result<bool, StoreError> {
    let key = format!("{}{case}", kind.key());
    let Some(keeper) = keeper(tx).await? else {
        return Ok(false);
    };
    if super::exists(tx, LAST_BACKUP, &[&key, &kind.key()]).await? {
        return Ok(false);
    }
    settle_backup(tx, kind).await?;
    let new = NewTodo {
        goal: None,
        task: None,
        what,
        why,
        recommend: kind.fix(),
        material: "",
        once_key: Some(&key),
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    Ok(super::todo_open(tx, &keeper, new).await?.is_some())
}

/// Closes the notice of this kind once its cause is gone.
pub(crate) async fn settle_backup(tx: &Transaction<'_>, kind: Backup) -> Result<(), StoreError> {
    for todo in super::todos_raised(tx, kind.key()).await? {
        super::todo_close(tx, todo, None, EndedBy::Core, None).await?;
    }
    Ok(())
}
