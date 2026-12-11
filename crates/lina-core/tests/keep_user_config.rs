//! The keeper's git reads no git config of the user or the system: a filter set up in the home folder's git config and
//! named by a repository's attributes does not run when the core keeps a copy. The only test of its binary, since it
//! points `HOME` at a folder of its own for the whole process.

use std::fs;
use std::process::Command;

use lina_core::permissions::keep::{self, Place};

#[test]
fn a_filter_in_the_home_folders_git_config_never_runs_in_the_keepers_git() {
    let root = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-keep-home-{}", uuid::Uuid::new_v4().simple()));
    let [home, work, kept] = ["home", "work", "core/kept"].map(|n| root.join(n));
    for d in [&home, &work, &kept] {
        fs::create_dir_all(d).unwrap();
    }
    let ran = root.join("ran");
    fs::write(
        home.join(".gitconfig"),
        format!("[filter \"spy\"]\n\tclean = touch {}; cat\n", ran.display()),
    )
    .unwrap();
    // SAFETY: this binary has no other test, so no other thread reads the environment.
    unsafe { std::env::set_var("HOME", &home) };
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(args)
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(done.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    fs::write(work.join("notes.txt"), "old\n").unwrap();
    git(&["add", "notes.txt"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-qm",
        "one",
    ]);
    fs::write(work.join(".gitattributes"), "* filter=spy\n").unwrap();
    fs::write(work.join("notes.txt"), "dirty\n").unwrap();
    let place = Place {
        workdir: &work,
        home: Some(&home),
        scratch: None,
        kept: &kept,
    };
    let handle = keep::command("echo new > notes.txt", &place).unwrap();
    assert!(handle.is_some(), "nothing was kept");
    assert!(
        !ran.exists(),
        "a filter of the home folder's git config ran"
    );
    fs::remove_dir_all(root).unwrap();
}
