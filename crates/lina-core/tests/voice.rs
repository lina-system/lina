//! `lina-core voice check` (lina#1464): the real binary on an invented persona and set, with the mock model as both
//! the agent's model and the judge. The set and output folders of a run are under the system's temporary folder, since
//! the check refuses every folder inside a repository, and the target folder is inside this one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

/// The invented set of tests/fixtures/voice.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice")
}

/// An empty folder of this test under the system's temporary folder.
fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("lina-voice-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A copy of the invented set in `folder`.
fn copy_fixture(folder: &Path) {
    fs::create_dir_all(folder).unwrap();
    for name in ["persona.md", "set.json"] {
        fs::copy(fixture().join(name), folder.join(name)).unwrap();
    }
}

/// `lina-core voice check <set> <output>` with these variables set.
fn voice_check(set: &Path, output: &Path, vars: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["voice", "check"])
        .arg(set)
        .arg(output)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

#[test]
fn a_set_folder_or_an_output_folder_inside_a_repository_is_refused() {
    let root = scratch("guard");
    // A repository as a worktree makes one: an entry named .git that is a file.
    let repository = root.join("repository");
    fs::create_dir_all(&repository).unwrap();
    fs::write(repository.join(".git"), "gitdir: elsewhere\n").unwrap();
    let inside = repository.join("set");
    copy_fixture(&inside);
    let outside = root.join("set");
    copy_fixture(&outside);
    // Nothing listens there: the folders are judged before anything is connected.
    let vars = [
        (
            "LINA_STORE_DSN",
            "host=127.0.0.1 port=9 user=lina_app dbname=none",
        ),
        (
            "LINA_STORE_OWNER_DSN",
            "host=127.0.0.1 port=9 user=lina dbname=none",
        ),
        ("MAGPIE_API_KEY", "synthetic-magpie-key"),
        ("MAGPIE_BASE_URL", "http://127.0.0.1:9/v1"),
        ("LINA_HOME", root.to_str().unwrap()),
    ];
    let canonical = repository.canonicalize().unwrap();

    let scores = root.join("scores");
    let refused = voice_check(&inside, &scores, &vars);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!(
            "{} is inside the repository at {}",
            inside.display(),
            canonical.display()
        )),
        "{stderr}"
    );
    assert!(!scores.exists());

    let scores = repository.join("scores");
    let refused = voice_check(&outside, &scores, &vars);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!(
            "{} is inside the repository at {}",
            scores.display(),
            canonical.display()
        )),
        "{stderr}"
    );
    assert!(!scores.exists());

    fs::remove_dir_all(root).unwrap();
}
