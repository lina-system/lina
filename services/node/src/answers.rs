//! The run's answers file (lina#573): the person's answers on the task as the claim and its notes give them, in
//! `runs/<run>/answers/answers.md`, out of every folder the run may write. The folder has mode 0700 and belongs to the
//! node's user. A container slot mounts it read-only at its own path, and no other run's container mounts it. A macOS
//! account slot reads it through an entry for that run's account only. A held run and the engine on the host are kept
//! to the folders their Landlock or sandbox profile lists, which do not hold it. A run with none of those runs as the
//! node's user, and only its tool's own sandbox holds it.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use lina_core::goals::contract::{RunAnswer, answers_file};
use rustix::fs::Mode;

use crate::folder::Dir;
use crate::slot::{self, SlotMount};

const DIR: &str = "answers";
const FILE: &str = "answers.md";
const OWNER_READ: Mode = Mode::from_raw_mode(0o400);

/// The folder of the run's answers under its run folder `run_root` (`runs/<run>`).
pub fn dir(run_root: &Path) -> PathBuf {
    run_root.join(DIR)
}

/// The folder mounted read-only at its own path in the run's container, so the path the brief names holds there too.
pub fn mount(run_root: &Path) -> SlotMount {
    let dir = slot::absolute_mount_path(&dir(run_root));
    SlotMount {
        source: dir.clone(),
        target: dir,
        readonly: true,
    }
}

pub struct Answers {
    dir: PathBuf,
    given: Vec<RunAnswer>,
}

impl Answers {
    /// Writes the answers the claim gave. A run claimed again gets a new run folder and the file anew.
    pub fn write(run_root: &Path, given: Vec<RunAnswer>) -> io::Result<Self> {
        let dir = slot::absolute_mount_path(&dir(run_root));
        DirBuilder::new().mode(0o700).recursive(true).create(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let answers = Self { dir, given };
        answers.save()?;
        Ok(answers)
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// The last words of the brief: the rules of the run name the file by them.
    pub fn brief_note(&self) -> String {
        format!("\n\nAnswers file: {}", self.path().display())
    }

    /// The answer a note hands, in place of an earlier version on the same to-do. The file holds it before the note
    /// reaches the tool.
    pub fn take(&mut self, answer: RunAnswer) -> io::Result<()> {
        match self.given.iter_mut().find(|a| a.todo == answer.todo) {
            Some(old) => *old = answer,
            None => self.given.push(answer),
        }
        self.save()
    }

    /// Replaced through a temporary file and a rename inside the folder, so a reader sees the old file or the new one
    /// and a read-only mount of the folder sees the new one.
    fn save(&self) -> io::Result<()> {
        let text = answers_file(&self.given);
        Dir::open(&self.dir, "")?.write_with(FILE, text.as_bytes(), OWNER_READ)
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use lina_core::goals::contract::{AnsweredBy, RunAnswer};
    use uuid::Uuid;

    use super::{Answers, mount};

    fn answer(todo: Uuid, words: &str) -> RunAnswer {
        RunAnswer {
            todo,
            question: "Which city?".to_owned(),
            answer: words.to_owned(),
            by: AnsweredBy::Person,
        }
    }

    #[test]
    fn a_note_replaces_the_answer_it_hands_and_the_folder_stays_the_nodes_alone() {
        let run = env::temp_dir().join(format!("lina-answers-{}", Uuid::new_v4()));
        let todo = Uuid::new_v4();
        let mut answers = Answers::write(&run, vec![answer(todo, "Berlin")]).unwrap();
        let path = answers.path();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("- Which city? -> Berlin\n")
        );
        answers.take(answer(todo, "Munich")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("- Which city? -> Munich\n") && !text.contains("Berlin"),
            "{text}"
        );
        let folder = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        let file = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!((folder & 0o777, file & 0o777), (0o700, 0o400));
        assert!(answers.brief_note().ends_with(&path.display().to_string()));
        let mounted = mount(&run);
        assert!(mounted.readonly && mounted.source == mounted.target);
        // write() stores the path before the folder exists, so it stays lexical.
        // mount() canonicalizes after creation. On macOS /var is /private/var.
        assert_eq!(
            fs::canonicalize(&mounted.source).unwrap(),
            fs::canonicalize(path.parent().unwrap()).unwrap()
        );
        fs::remove_dir_all(&run).unwrap();
    }
}
