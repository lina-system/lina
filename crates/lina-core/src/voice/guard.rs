//! A set and its scores stay outside every repository: a persona, its situations and the answers are private, and a
//! file inside a checkout can be committed.

use std::path::{self, Path};

use super::VoiceError;

/// Refuses `folder` when it or one of its ancestors holds an entry named `.git`: a folder, or a file as in a worktree.
/// The folder is judged made absolute and canonical; one that does not exist yet by its nearest existing ancestor.
pub fn outside_repository(folder: &Path) -> Result<(), VoiceError> {
    let unreadable = |source| VoiceError::Read {
        path: folder.to_owned(),
        source,
    };
    let absolute = path::absolute(folder).map_err(unreadable)?;
    let existing = absolute
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .unwrap_or(&absolute);
    let canonical = existing.canonicalize().map_err(unreadable)?;
    match canonical
        .ancestors()
        .find(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())
    {
        Some(root) => Err(VoiceError::InRepository {
            folder: folder.to_owned(),
            root: root.to_owned(),
        }),
        None => Ok(()),
    }
}
