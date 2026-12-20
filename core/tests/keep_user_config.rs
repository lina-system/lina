//! The keeper's git and the home folder's git config: a program that config names never runs when the core keeps a
//! copy, and an undo still puts back the bytes the user's own git wrote with it. The only test of its binary, since it
//! points `HOME` at a folder of its own for the whole process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::permissions::keep::{self, Place};

struct Repo {
    home: PathBuf,
    work: PathBuf,
    kept: PathBuf,
}

impl Repo {
    fn new(root: &Path, home: &Path, name: &str) -> Self {
        let [work, kept] = [name.to_owned(), format!("{name}-core/kept")].map(|n| root.join(n));
        for d in [&work, &kept] {
            fs::create_dir_all(d).unwrap();
        }
        let repo = Self {
            home: home.to_owned(),
            work,
            kept,
        };
        repo.sh("git init -q && git config user.name t && git config user.email t@example.com");
        repo
    }

    fn sh(&self, script: &str) {
        let done = Command::new("sh")
            .args(["-c", script])
            .current_dir(&self.work)
            .status()
            .unwrap();
        assert!(done.success(), "{script}");
    }

    fn place(&self) -> Place<'_> {
        Place {
            workdir: &self.work,
            home: Some(&self.home),
            scratch: None,
            kept: &self.kept,
        }
    }

    /// Commits `file` and makes it older than the index, so git trusts its stat and sees it clean.
    fn commit(&self, file: &str) {
        self.sh(&format!(
            "git add -A && git commit -qm one && touch -t 202001010000 {file} && sleep 1 && git status -s >/dev/null"
        ));
    }

    /// Keeps, runs `text`, undoes it, and gives back the bytes of `file` after the undo.
    fn undone(&self, text: &str, file: &str) -> Vec<u8> {
        let mut handle = keep::command(text, &self.place())
            .unwrap()
            .unwrap_or_else(|| panic!("nothing kept for {text}"));
        self.sh(text);
        handle.after = Some(keep::prints(&self.kept, &handle));
        keep::restore(&self.kept, &handle).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        fs::read(self.work.join(file)).unwrap()
    }
}

#[test]
fn the_keepers_git_runs_no_program_of_the_home_folders_config_and_undoes_to_the_bytes_it_shapes() {
    let root = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-keep-home-{}", uuid::Uuid::new_v4().simple()));
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let ran = root.join("ran");
    fs::write(
        home.join(".gitconfig"),
        format!(
            "[filter \"spy\"]\n\tclean = touch {}; cat\n\
             [filter \"sq\"]\n\tclean = sed s/expanded/compact/\n\tsmudge = sed s/compact/expanded/\n\
             [core]\n\tautocrlf = true\n",
            ran.display()
        ),
    )
    .unwrap();
    // SAFETY: this binary has no other test, so no other thread reads the environment.
    unsafe { std::env::set_var("HOME", &home) };

    // A filter the home folder's config sets up runs nothing.
    let spied = Repo::new(&root, &home, "spied");
    spied.sh("echo old > notes.txt");
    spied.commit("notes.txt");
    spied.sh("echo '* filter=spy' > .gitattributes && echo dirty > notes.txt");
    assert!(
        keep::command("echo new > notes.txt", &spied.place())
            .unwrap()
            .is_some()
    );
    assert!(
        !ran.exists(),
        "a filter of the home folder's git config ran"
    );

    // A file that filter changes comes back with the bytes it had, not those git holds.
    let squeezed = Repo::new(&root, &home, "squeezed");
    squeezed.sh("echo '*.dat filter=sq' > .gitattributes && echo expanded > a.dat");
    squeezed.commit("a.dat");
    squeezed.sh(r#"test "$(git cat-file -p HEAD:a.dat)" = compact"#);
    assert_eq!(squeezed.undone("rm a.dat", "a.dat"), b"expanded\n");

    // A file the home folder's line endings shaped comes back with them.
    let ended = Repo::new(&root, &home, "ended");
    fs::write(ended.work.join("crlf.txt"), "one\r\n").unwrap();
    ended.commit("crlf.txt");
    ended.sh(r#"test "$(git cat-file -p HEAD:crlf.txt)" = one"#);
    assert_eq!(ended.undone("rm crlf.txt", "crlf.txt"), b"one\r\n");

    fs::remove_dir_all(root).unwrap();
}
