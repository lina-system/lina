//! A set and its scores stay outside every repository: a persona, its situations and the answers are private, and a
//! file inside a checkout can be committed.

use std::path::{self, Component, Path, PathBuf};

use super::VoiceError;

/// Refuses `folder` when it or one of its ancestors holds an entry named `.git`: a folder, or a file as in a worktree.
/// The folder is checked where the system would make it: each part that exists is made canonical, so a link is
/// followed, and a `..` after a part that does not exist yet steps back out of that part.
pub fn outside_repository(folder: &Path) -> Result<(), VoiceError> {
    let absolute = path::absolute(folder).map_err(|source| VoiceError::Read {
        path: folder.to_owned(),
        source,
    })?;
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
        if let Ok(canonical) = resolved.canonicalize() {
            resolved = canonical;
        }
    }
    match resolved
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
