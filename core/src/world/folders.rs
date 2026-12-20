//! One-time move of per-agent state from `<home>/profiles/<agent>` to `<home>/agents/<agent>`.

use std::{fs, io, path::Path};

/// Renames each `profiles/<agent>` folder to `agents/<agent>` unless `agents/<agent>` exists already.
/// Returns the agents moved. A folder left in `profiles/` has a counterpart in `agents/` that
/// may hold newer state, and this never writes over it.
pub fn adopt(home: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(home.join("profiles")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut moved = Vec::new();
    for entry in entries {
        let entry = entry?;
        let to = home.join("agents").join(entry.file_name());
        if !entry.file_type()?.is_dir() || to.symlink_metadata().is_ok() {
            continue;
        }
        fs::create_dir_all(home.join("agents"))?;
        fs::rename(entry.path(), &to)?;
        moved.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::adopt;
    use std::{fs, path::Path};
    use uuid::Uuid;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_profile_folder_moves_to_agents_once_and_an_existing_agent_folder_is_kept() {
        let home =
            std::env::temp_dir().join(format!("lina-agent-folders-{}", Uuid::new_v4().simple()));
        write(
            &home.join("profiles/alpha/skills/standup/SKILL.md"),
            "alpha skill",
        );
        write(&home.join("profiles/beta/notes.md"), "old beta");
        write(&home.join("agents/beta/notes.md"), "new beta");

        assert_eq!(adopt(&home).unwrap(), ["alpha"]);
        let read = |p: &str| fs::read_to_string(home.join(p)).unwrap();
        assert_eq!(read("agents/alpha/skills/standup/SKILL.md"), "alpha skill");
        assert!(!home.join("profiles/alpha").exists());
        assert_eq!(read("agents/beta/notes.md"), "new beta");
        assert_eq!(read("profiles/beta/notes.md"), "old beta");

        assert!(adopt(&home).unwrap().is_empty());
        assert_eq!(read("agents/alpha/skills/standup/SKILL.md"), "alpha skill");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_home_with_no_profiles_folder_is_left_as_it_is() {
        let home =
            std::env::temp_dir().join(format!("lina-agent-folders-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&home).unwrap();
        assert!(adopt(&home).unwrap().is_empty());
        assert!(!home.join("agents").exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
