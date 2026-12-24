//! Each command runs for real in a scratch room after its scope is kept, then is undone; the room must come back byte
//! for byte. Most of these the text alone could never name: the scope, not the text, is what makes them undoable.

use std::collections::BTreeMap;

use super::*;

struct Room {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
    scratch: PathBuf,
    kept: PathBuf,
}

impl Room {
    fn new() -> Self {
        let root = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("lina-keep-{}", Uuid::new_v4().simple()));
        let [work, home, scratch, kept] =
            ["work", "home", "scratch", "core/kept"].map(|n| root.join(n));
        for d in [&work, &home, &scratch, &kept] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            root,
            work,
            home,
            scratch,
            kept,
        }
    }
    fn place(&self) -> Place<'_> {
        Place {
            workdir: &self.work,
            home: Some(&self.home),
            scratch: Some(&self.scratch),
            kept: &self.kept,
        }
    }
    fn put(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            let p = self.work.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
    }
    fn sh(&self, text: &str) {
        let out = Command::new("bash")
            .args(["-c", text])
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{text}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn repo(&self) {
        self.sh(
            "git init -q && git config user.name t && git config user.email t@example.com && git config gc.auto 0 \
             && echo one > f && git add f && git commit -qm one && echo two > f && echo staged > g && git add g",
        );
    }
    fn kept(&self, text: &str) -> Handle {
        command(text, &self.place())
            .unwrap()
            .unwrap_or_else(|| panic!("nothing kept for {text}"))
    }
    /// Keeps, runs `text`, then undoes it: the files under `at` before, after the command, and after the undo.
    fn round_at(&self, text: &str, at: &Path) -> (Handle, [BTreeMap<String, Vec<u8>>; 3]) {
        let before = files(at);
        let mut handle = self.kept(text);
        self.sh(text);
        let ran = files(at);
        handle.after = Some(prints(&self.kept, &handle));
        restore(&self.kept, &handle).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        (handle, [before, ran, files(at)])
    }
    fn round(&self, text: &str) -> [BTreeMap<String, Vec<u8>>; 3] {
        self.round_at(text, &self.work).1
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Every entry under `dir` but a `.git`, with a file's bytes, a link's target and a folder's name.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.file_name() == Some(".git".as_ref()) {
                continue;
            }
            let rel = p.strip_prefix(base).unwrap().display().to_string();
            let meta = p.symlink_metadata().unwrap();
            if meta.file_type().is_symlink() {
                out.insert(
                    rel,
                    fs::read_link(&p)
                        .unwrap()
                        .into_os_string()
                        .into_encoded_bytes(),
                );
            } else if meta.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(&p, base, out);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

const TREE: &[(&str, &str)] = &[
    ("data/a.txt", "alpha"),
    ("data/deep/b.txt", "beta"),
    ("data/keep.md", "kept"),
    ("notes.txt", "old notes"),
    ("other.txt", "other"),
    ("src/other.txt", "new other"),
];

#[test]
fn every_delete_or_overwrite_is_undone_byte_for_byte_whatever_its_text_names() {
    let script = "printf 'rm -r data\\n' > ../clean.sh && bash ../clean.sh";
    for text in [
        // The forms a parser was asked to name, one by one.
        "rm -r data",
        "rm -rf data notes.txt",
        "find data -name '*.txt' -delete",
        "find data -name '*.txt' -exec rm {} notes.txt \\;",
        "ls data/*.txt | xargs rm",
        "echo 'data/a.txt notes.txt' | xargs rm",
        "echo data/a.txt | xargs rm notes.txt",
        "cd data && rm -r deep",
        "echo new > notes.txt",
        "echo more >> notes.txt",
        "printf x | tee notes.txt",
        "cp other.txt notes.txt",
        "mv other.txt notes.txt",
        "sed -i.bak 's/old/new/' notes.txt",
        "perl -pi -e 's/old/new/' notes.txt",
        "cp src/*.txt data/",
        "cp -R src/. data/",
        // What no parser can name: the path is built, hidden in a script, or deleted by another program.
        "D=data; rm -r \"$D\"",
        "f=notes; rm \"$f.txt\"",
        "set -- data; rm -r \"$1\"",
        script,
        "python3 -c \"import shutil; shutil.rmtree('data')\"",
        ": > notes.txt",
        "> notes.txt",
        "rm -rf -- *",
        "truncate -s 0 notes.txt",
        "dd if=/dev/null of=notes.txt",
        "eval \"$(echo rm -r data)\"",
    ] {
        let room = Room::new();
        room.put(TREE);
        let [before, ran, undone] = room.round(text);
        assert_ne!(before, ran, "{text} changed nothing");
        assert_eq!(before, undone, "{text}");
    }
}

#[test]
fn names_git_quotes_and_odd_bytes_come_back() {
    let room = Room::new();
    room.put(&[
        ("a\"b", "quote"),
        ("back\\slash", "backslash"),
        ("new\nline", "newline"),
        ("caf\u{e9}", "accent"),
        ("-dash", "dash"),
    ]);
    let [before, ran, undone] = room.round("rm -f -- *");
    assert!(ran.is_empty() && before == undone, "{ran:?}");
}

#[test]
fn a_path_named_outside_the_folder_is_kept_with_it() {
    let room = Room::new();
    let outside = room.root.join("outside");
    fs::create_dir_all(outside.join("data")).unwrap();
    fs::write(outside.join("data/x.bin"), (0..=255u8).collect::<Vec<_>>()).unwrap();
    for text in [
        format!("rm -rf {}/data", outside.display()),
        format!("X={}; rm -rf \"$X/data\"", outside.display()),
    ] {
        let (handle, [before, ran, undone]) = room.round_at(&text, &outside);
        assert!(ran.is_empty() && before == undone, "{text}: {handle:?}");
    }
    // A `..` after a link leaves the folder the link points to.
    fs::create_dir_all(room.root.join("other/sub")).unwrap();
    fs::write(room.root.join("other/victim"), "far").unwrap();
    symlink(room.root.join("other/sub"), room.work.join("link")).unwrap();
    let (_, [before, ran, undone]) = room.round_at("rm link/../victim", &room.root.join("other"));
    assert!(!ran.contains_key("victim") && before == undone);
}

#[test]
fn a_write_through_a_symlink_and_a_file_with_another_name_come_back() {
    for text in [
        "printf new > link.txt",
        "mv other.txt link.txt",
        "cp other.txt link.txt",
    ] {
        let room = Room::new();
        room.put(&[("real.txt", "old real"), ("other.txt", "other")]);
        symlink("real.txt", room.work.join("link.txt")).unwrap();
        let [before, ran, undone] = room.round(text);
        assert!(before != ran && before == undone, "{text}");
    }
    // Nothing is linked into the store, so an edit through a surviving name cannot change the kept bytes.
    let room = Room::new();
    room.put(&[("a.txt", "old")]);
    room.sh("ln a.txt b.txt");
    let mut handle = room.kept("rm a.txt");
    room.sh("rm a.txt && echo newer > b.txt");
    handle.after = Some(prints(&room.kept, &handle));
    restore(&room.kept, &handle).unwrap();
    assert_eq!(fs::read_to_string(room.work.join("a.txt")).unwrap(), "old");
}

#[test]
fn a_work_tree_comes_back_with_its_changes_and_its_untracked_and_ignored_files() {
    for text in [
        "git reset --hard",
        "git reset --hard HEAD~0",
        "git checkout -- f",
        "git checkout .",
        "git clean -fdx",
        "git clean -ffdx",
        "git stash -q && git stash drop -q",
        "rm -rf .env build-notes/ && git rm -qf f",
    ] {
        let room = Room::new();
        room.repo();
        room.put(&[
            (".gitignore", ".env\ntarget/\n"),
            (".env", "SECRET=1"),
            ("build-notes/n.md", "mine"),
            ("loose.txt", "untracked"),
        ]);
        room.sh("mkdir nested && git -C nested init -q && echo inner > nested/x");
        let [before, ran, undone] = room.round(text);
        assert_ne!(before, ran, "{text} changed nothing");
        assert_eq!(before, undone, "{text}");
    }
    // A file the index does not track but the commit written out does: the reset writes over it.
    let room = Room::new();
    room.repo();
    room.sh("git commit -qam two && git rm -q f && git commit -qm gone && echo mine > f");
    let head = git(&room.work, &["rev-parse", "HEAD"]);
    let [before, ran, undone] = room.round("git reset --hard HEAD~1");
    assert_eq!(
        (before["f"].as_slice(), ran["f"].as_slice()),
        (&b"mine\n"[..], &b"two\n"[..])
    );
    assert_eq!(before, undone);
    assert_eq!(git(&room.work, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_work_tree_removed_with_its_repository_comes_back_whole() {
    let status = |room: &Room| {
        [
            "rev-parse HEAD",
            "symbolic-ref HEAD",
            "diff --cached --name-status",
            "diff --name-status",
            "status --porcelain --ignored",
        ]
        .map(|args| git(&room.work, &args.split(' ').collect::<Vec<_>>()))
    };
    for text in ["rm -rf .git", "rm -rf .git/objects", "rm -rf \"$PWD\""] {
        let room = Room::new();
        room.repo();
        room.put(&[
            (".gitignore", ".env\n"),
            (".env", "SECRET=1"),
            ("loose.txt", "untracked"),
        ]);
        let was = status(&room);
        let [before, ran, undone] = room.round(text);
        assert_eq!(before, undone, "{text}: {ran:?}");
        assert_eq!(status(&room), was, "{text}");
    }
}

#[test]
fn a_file_the_command_began_to_track_comes_back_after_git_resets_the_index() {
    let room = Room::new();
    room.repo();
    room.put(&[("new.txt", "mine")]);
    let [before, ran, undone] = room.round("git add new.txt");
    assert_eq!(before, ran);
    assert_eq!(before, undone);
    assert_eq!(
        git(&room.work, &["ls-files", "new.txt"]).as_deref(),
        Some("")
    );
}

#[test]
fn an_undo_never_writes_over_a_tracked_file_made_again_that_was_missing_before() {
    let room = Room::new();
    room.repo();
    room.sh("git commit -qm staged && rm g");
    let mut handle = room.kept("echo three > f");
    room.sh("echo three > f");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo newer > g");
    let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
        panic!("wrote over a newer file git tracks")
    };
    assert!(paths.contains(&room.work.join("g")), "{paths:?}");
    assert_eq!(fs::read_to_string(room.work.join("g")).unwrap(), "newer\n");
}

#[test]
fn an_undo_never_removes_a_file_made_where_git_would_make_a_folder() {
    let room = Room::new();
    room.repo();
    room.put(&[("node/file", "tracked")]);
    room.sh("git add node && git commit -qm node && rm -r node");
    let mut handle = room.kept("echo three > f");
    room.sh("echo three > f");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo newer > node");
    let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
        panic!("removed a newer file standing where git makes a folder")
    };
    assert!(paths.contains(&room.work.join("node")), "{paths:?}");
    assert_eq!(
        fs::read_to_string(room.work.join("node")).unwrap(),
        "newer\n"
    );
}

#[test]
fn edits_git_is_told_to_ignore_come_back() {
    for mark in ["--assume-unchanged", "--skip-worktree"] {
        let room = Room::new();
        room.repo();
        room.sh(&format!(
            "git commit -qam two && echo mine > f && git update-index {mark} f"
        ));
        let [before, ran, undone] = room.round("echo broken > f");
        assert_eq!(
            (before["f"].as_slice(), ran["f"].as_slice()),
            (&b"mine\n"[..], &b"broken\n"[..]),
            "{mark}"
        );
        assert_eq!(before, undone, "{mark}");
        // Git puts back another file it tracks: the hidden edits it rewrites on the way come back too.
        let room = Room::new();
        room.repo();
        room.sh(&format!(
            "git commit -qam two && echo mine > f && git update-index {mark} f"
        ));
        let [before, ran, undone] = room.round("echo broken > g");
        assert_eq!(
            (ran["f"].as_slice(), ran["g"].as_slice()),
            (&b"mine\n"[..], &b"broken\n"[..]),
            "{mark}"
        );
        assert_eq!(before, undone, "{mark}: another file");
    }
}

#[test]
fn a_quoted_folder_with_a_space_outside_the_folder_is_kept() {
    let room = Room::new();
    let far = room.root.join("far/old files");
    fs::create_dir_all(&far).unwrap();
    fs::write(far.join("a.txt"), "far").unwrap();
    let text = format!("rm -rf \"{}\"", far.display());
    room.round_at(&text, &room.root.join("far"));
    assert_eq!(fs::read_to_string(far.join("a.txt")).unwrap(), "far");
}

#[test]
fn files_under_a_folder_that_stands_where_git_tracks_a_link_come_back() {
    let room = Room::new();
    room.repo();
    room.sh("ln -s f node && git add node && git commit -qm link && rm node && mkdir node && echo mine > node/personal");
    let [before, ran, undone] = room.round("echo broken > g");
    assert_eq!(ran["node/personal"], b"mine\n");
    assert_eq!(before, undone);
}

#[test]
fn a_symlink_named_outside_the_folder_is_kept_as_a_link() {
    let room = Room::new();
    let far = room.root.join("far");
    fs::create_dir_all(&far).unwrap();
    fs::write(room.root.join("target.txt"), "t").unwrap();
    symlink(room.root.join("target.txt"), far.join("link")).unwrap();
    let text = format!("rm {}", far.join("link").display());
    let (_, [before, ran, undone]) = room.round_at(&text, &far);
    assert!(
        before.contains_key("link") && !ran.contains_key("link"),
        "{ran:?}"
    );
    assert_eq!(before, undone);
}

#[test]
fn an_undo_never_checks_out_a_branch_that_moved_after_the_command() {
    let room = Room::new();
    room.repo();
    let mut handle = room.kept("git checkout -q -b other");
    room.sh("git checkout -q -b other");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh(
        "git worktree add -q ../wt master 2>/dev/null || git worktree add -q ../wt main; \
         cd ../wt && echo e > extra && git add extra && git -c user.name=t -c user.email=t@example.com commit -qm extra && cd - >/dev/null \
         && git worktree remove --force ../wt && echo newer > extra",
    );
    let Err(Unrestored::Changed(_)) = restore(&room.kept, &handle) else {
        panic!("checked out a branch that moved after the command")
    };
    assert_eq!(
        fs::read_to_string(room.work.join("extra")).unwrap(),
        "newer\n"
    );
}

#[test]
fn an_undo_never_resets_a_branch_that_moved_after_the_command() {
    let room = Room::new();
    room.repo();
    let mut handle = room.kept("git checkout -q -b other");
    room.sh("git checkout -q -b other");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh(
        "git worktree add -q ../wt master 2>/dev/null || git worktree add -q ../wt main; \
         cd ../wt && echo h > h && git add h && git -c user.name=t -c user.email=t@example.com commit -qm h && cd - >/dev/null \
         && git worktree remove --force ../wt",
    );
    let tips = || {
        git(
            &room.work,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ],
        )
    };
    let moved = tips();
    assert!(
        matches!(restore(&room.kept, &handle), Err(Unrestored::Changed(_))),
        "reset a branch that moved after the command"
    );
    assert_eq!(tips(), moved);
}

#[test]
fn a_write_through_a_link_that_leads_out_of_the_folder_is_undone() {
    let room = Room::new();
    let far = room.root.join("far");
    fs::create_dir_all(&far).unwrap();
    fs::write(far.join("t.txt"), "far").unwrap();
    symlink(far.join("t.txt"), room.work.join("link.txt")).unwrap();
    symlink(&far, room.work.join("dir")).unwrap();
    for text in ["printf new > link.txt", "rm dir/t.txt"] {
        let (handle, [before, ran, undone]) = room.round_at(text, &far);
        assert!(
            handle
                .roots
                .iter()
                .any(|r| r.path.starts_with(fs::canonicalize(&far).unwrap())),
            "{text}: {:?}",
            handle.roots
        );
        assert_ne!(before, ran, "{text}");
        assert_eq!(before, undone, "{text}");
    }
}

#[test]
fn an_undo_after_git_metadata_went_still_guards_what_git_tracks() {
    let room = Room::new();
    room.repo();
    room.sh("git commit -qm staged && rm g");
    let mut handle = room.kept("rm -rf .git");
    room.sh("rm -rf .git");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo newer > g");
    let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
        panic!("wrote over a newer file git tracks after .git went")
    };
    assert!(paths.contains(&room.work.join("g")), "{paths:?}");
    assert_eq!(fs::read_to_string(room.work.join("g")).unwrap(), "newer\n");
}

#[test]
fn an_undo_never_removes_build_output_under_a_folder_where_git_tracks_a_link() {
    let room = Room::new();
    room.repo();
    room.sh("ln -s f node && git add node && git commit -qm link && rm node && mkdir -p node/build && echo mine > node/personal");
    let mut handle = room.kept("echo broken > g");
    room.sh("echo broken > g");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo newer > node/build/newer.txt");
    let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
        panic!("removed newer build output under a folder git displaces")
    };
    assert!(
        paths.contains(&room.work.join("node/build/newer.txt")),
        "{paths:?}"
    );
    assert_eq!(
        fs::read_to_string(room.work.join("node/build/newer.txt")).unwrap(),
        "newer\n"
    );
}

#[test]
fn hidden_edits_to_a_tracked_file_in_a_build_folder_come_back() {
    for mark in ["--assume-unchanged", "--skip-worktree"] {
        let room = Room::new();
        room.repo();
        room.put(&[("build/config.py", "tracked")]);
        room.sh(&format!("git add -f build/config.py && git commit -qm build && echo mine > build/config.py && git update-index {mark} build/config.py"));
        let [before, ran, undone] = room.round("printf overwritten > build/config.py");
        assert_eq!(before["build/config.py"], b"mine\n", "{mark}");
        assert_eq!(ran["build/config.py"], b"overwritten", "{mark}");
        assert_eq!(before, undone, "{mark}");
    }
}

#[test]
fn a_staged_new_file_the_command_untracked_comes_back_staged() {
    let room = Room::new();
    room.repo();
    let staged = || git(&room.work, &["diff", "--cached", "--name-only"]);
    let was = staged();
    let [before, ran, undone] = room.round("git rm -q --cached g");
    assert_eq!(before, ran);
    assert_eq!(before, undone);
    assert_eq!(staged(), was);
}

#[test]
fn a_repository_with_no_commit_yet_comes_back_with_what_it_staged() {
    for text in ["rm -rf .git", "git rm -qf --cached s"] {
        let room = Room::new();
        room.sh("git init -q && echo staged > s && git add s && echo work > s");
        let [before, _, undone] = room.round(text);
        assert_eq!(before, undone, "{text}");
        assert_eq!(
            git(&room.work, &["show", ":s"]).as_deref(),
            Some("staged"),
            "{text}"
        );
    }
}

#[test]
fn a_repository_missing_its_head_comes_back() {
    let room = Room::new();
    room.repo();
    let head = git(&room.work, &["rev-parse", "HEAD"]);
    let [before, _, undone] = room.round("rm .git/HEAD && echo broken > f");
    assert_eq!(before, undone);
    assert_eq!(git(&room.work, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_lone_file_removed_from_git_comes_back_and_never_over_a_newer_one() {
    for name in ["config", "HEAD", "index"] {
        let room = Room::new();
        room.repo();
        let path = room.work.join(".git").join(name);
        let (bytes, staged) = (
            fs::read(&path).unwrap(),
            git(&room.work, &["ls-files", "-s"]),
        );
        let text = format!("rm .git/{name}");
        let [before, _, undone] = room.round(&text);
        assert_eq!(before, undone, "{name}");
        assert_eq!(git(&room.work, &["ls-files", "-s"]), staged, "{name}");
        if name != "index" {
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
        }
        let mut handle = room.kept(&text);
        room.sh(&text);
        handle.after = Some(prints(&room.kept, &handle));
        fs::write(&path, "newer").unwrap();
        assert!(
            matches!(restore(&room.kept, &handle), Err(Unrestored::Changed(p)) if p.contains(&path)),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"newer", "{name}");
    }
}

#[test]
fn a_packed_ref_moved_after_the_command_is_never_put_back_to_its_old_value() {
    let room = Room::new();
    room.repo();
    git(&room.work, &["tag", "v1"]);
    let first = git(&room.work, &["rev-parse", "v1"]);
    let [before, _, undone] = room.round("git pack-refs --all");
    assert_eq!(before, undone);
    assert_eq!(git(&room.work, &["rev-parse", "v1"]), first);

    let text = "git pack-refs --all";
    let mut handle = room.kept(text);
    room.sh(text);
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("git commit -q --allow-empty -m newer && git tag -f v1 && git pack-refs --all");
    let newer = git(&room.work, &["rev-parse", "v1"]);
    assert_ne!(newer, first);
    let tag = room.work.join(".git/refs/tags/v1");
    assert!(
        matches!(restore(&room.kept, &handle), Err(Unrestored::Changed(p)) if p.contains(&tag)),
        "the newer tag was not reported"
    );
    assert_eq!(git(&room.work, &["rev-parse", "v1"]), newer);
}

#[test]
fn stored_files_of_a_snapshot_being_made_are_not_collected() {
    let room = Room::new();
    room.put(TREE);
    let old = room.kept("rm notes.txt");
    let held = hold(&room.kept, false).unwrap();
    let fresh = put(&room.kept, &room.work.join("notes.txt")).unwrap();
    let kept = room.kept.clone();
    let collector = std::thread::spawn(move || discard(&kept, &old));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        object(&room.kept, &fresh).exists(),
        "collected while a snapshot was being made"
    );
    assert!(
        !collector.is_finished(),
        "collection did not wait for the snapshot"
    );
    drop(held);
    collector.join().unwrap();
}

#[test]
fn a_write_that_keeps_the_modification_time_is_seen_and_undone() {
    let room = Room::new();
    room.put(&[("notes.txt", "old")]);
    let text = "cp -p notes.txt .t && printf new > notes.txt && touch -r .t notes.txt && rm .t";
    let [before, ran, undone] = room.round(text);
    assert_eq!(ran["notes.txt"], b"new");
    assert_eq!(before, undone);
}

#[test]
fn folders_a_build_makes_again_are_left_out_of_a_work_tree_and_nothing_else() {
    let room = Room::new();
    room.repo();
    room.put(&[
        ("target/debug/big", "artifact"),
        ("node_modules/x/index.js", "dep"),
        (".env", "SECRET=1"),
    ]);
    let handle = room.kept("cargo clean");
    let snapshot = read_snapshot(&room.kept, handle.id).unwrap();
    let names: Vec<String> = snapshot.scopes[0]
        .files
        .iter()
        .map(|f| f.path.display().to_string())
        .collect();
    assert!(names.contains(&".env".to_owned()), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("target") || n.starts_with("node_modules")),
        "{names:?}"
    );
}

#[test]
fn a_path_named_inside_a_build_folder_is_kept_in_every_spelling() {
    let room = Room::new();
    room.repo();
    let notes = room.work.join("build/notes.txt");
    for text in [
        "rm 'build/my notes.txt'",
        "rm 'build/my 'notes.txt",
        "rm build/my\\ notes.txt",
        "rm \"build/my \"notes.txt",
        "echo $(rm 'build/my notes.txt')",
        "echo \"$(rm 'build/my notes.txt')\"",
        "echo `rm \"build/my notes.txt\"`",
    ] {
        room.put(&[("build/my notes.txt", "spaced notes")]);
        let [before, ran, after] = room.round(text);
        assert_ne!(before, ran, "{text}");
        assert_eq!(before, after, "{text}");
    }
    for text in [
        "rm build/notes.txt".to_owned(),
        "rm ./build/notes.txt".to_owned(),
        "rm 'build/notes.txt'".to_owned(),
        "rm \"build\"/notes.txt".to_owned(),
        "mkdir -p src && rm src/../build/notes.txt".to_owned(),
        "printf changed >build/notes.txt".to_owned(),
        "printf more>>build/notes.txt".to_owned(),
        "true&&rm build/notes.txt".to_owned(),
        "echo $(rm build/notes.txt)".to_owned(),
        "echo `rm build/notes.txt`".to_owned(),
        "echo \"$(rm 'build/notes.txt')\"".to_owned(),
        format!("rm {}", notes.display()),
        format!("rm '{}'", notes.display()),
    ] {
        room.put(&[("build/notes.txt", "untracked notes")]);
        let [before, ran, after] = room.round(&text);
        assert_ne!(before, ran, "{text}");
        assert_eq!(before, after, "{text}");
    }
}

#[test]
fn a_command_run_inside_a_build_output_folder_of_a_work_tree_is_kept() {
    let room = Room::new();
    room.repo();
    room.put(&[
        ("target/tmp/run/data/a.txt", "alpha"),
        ("target/tmp/run/node_modules/m.js", "m"),
        ("target/out.o", "o"),
    ]);
    let run = room.work.join("target/tmp/run");
    let place = Place {
        workdir: &run,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &room.kept,
    };
    let mut handle = command("rm -r data", &place).unwrap().unwrap();
    let snapshot = read_snapshot(&room.kept, handle.id).unwrap();
    let paths: Vec<&Path> = snapshot.scopes[0]
        .files
        .iter()
        .map(|f| f.path.as_path())
        .collect();
    assert!(
        paths.contains(&Path::new("target/tmp/run/data/a.txt")),
        "{paths:?}"
    );
    assert!(
        !paths.iter().any(
            |p| p.starts_with("target/tmp/run/node_modules") || *p == Path::new("target/out.o")
        ),
        "{paths:?}"
    );
    room.sh("rm -r target/tmp/run/data");
    handle.after = Some(prints(&room.kept, &handle));
    restore(&room.kept, &handle).unwrap();
    assert_eq!(fs::read_to_string(run.join("data/a.txt")).unwrap(), "alpha");
}

#[test]
fn a_tracked_file_in_a_folder_named_like_build_output_comes_back() {
    let room = Room::new();
    room.repo();
    room.put(&[("build/config.py", "tracked"), ("build/out.o", "artifact")]);
    room.sh("git add -f build/config.py && git commit -qm build");
    let [before, ran, undone] = room.round("echo broken > build/config.py");
    assert_ne!(before["build/config.py"], ran["build/config.py"]);
    assert_eq!(before, undone);
}

#[test]
fn an_undo_never_removes_what_was_added_under_a_folder_the_command_made() {
    let room = Room::new();
    room.put(TREE);
    let mut handle = room.kept("mkdir -p made/deep && echo x > made/deep/x");
    room.sh("mkdir -p made/deep && echo x > made/deep/x");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo newer > made/newer.txt && mkdir -p made/node_modules && echo dep > made/node_modules/d");
    let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
        panic!("removed a folder holding newer files")
    };
    assert!(
        paths.contains(&room.work.join("made/newer.txt")),
        "{paths:?}"
    );
    assert_eq!(
        fs::read_to_string(room.work.join("made/newer.txt")).unwrap(),
        "newer\n"
    );
}

#[test]
fn a_file_kept_before_is_not_stored_again() {
    let room = Room::new();
    room.put(TREE);
    room.kept("touch x");
    let size = store_size(&room.kept);
    room.kept("touch y");
    room.put(&[("data/a.txt", "changed")]);
    room.kept("touch z");
    assert_eq!(store_size(&room.kept), size + "changed".len() as u64);
    // It holds the person's files as they were, secrets too: only its owner may read it.
    let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
    let any = fs::read_dir(room.kept.join(OBJECTS))
        .unwrap()
        .flatten()
        .find(|d| d.file_name() != "tmp")
        .unwrap();
    let object = fs::read_dir(any.path())
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    assert_eq!((mode(&room.kept), mode(&object)), (0o700, 0o600));
}

#[test]
fn a_scope_over_the_caps_keeps_nothing() {
    let room = Room::new();
    room.put(TREE);
    let few = Caps {
        files: 3,
        bytes: 1 << 20,
    };
    assert_eq!(
        command_within("rm -r data", &room.place(), few),
        Err(Unkept::TooLarge)
    );
    let small = Caps {
        files: 100,
        bytes: 4,
    };
    assert_eq!(
        command_within("rm -r data", &room.place(), small),
        Err(Unkept::TooLarge)
    );
    // Past the limit only at the last file: nothing was stored on the way, so a large scope asks at once (lina#611).
    let all: u64 = TREE.iter().map(|(_, c)| c.len() as u64).sum();
    let late = Caps {
        files: 100,
        bytes: all - 1,
    };
    assert_eq!(
        command_within("rm -r data", &room.place(), late),
        Err(Unkept::TooLarge)
    );
    assert!(fs::read_dir(room.kept.join(SNAPSHOTS)).map_or(true, |mut d| d.next().is_none()));
    assert_eq!(store_size(&room.kept), 0);
}

#[test]
fn a_repository_whose_changes_cannot_be_stashed_keeps_nothing() {
    let room = Room::new();
    room.repo();
    room.sh(
        "git commit -qam two && git switch -qc side && echo side > f && git commit -qam side && git switch -q - \
         && echo main > f && git commit -qam main && (git merge -q side || true)",
    );
    assert!(matches!(
        command("git reset --hard", &room.place()),
        Err(Unkept::Failed(_))
    ));
}

#[test]
fn git_probes_get_none_of_the_cores_environment_and_run_no_fsmonitor() {
    let room = Room::new();
    room.repo();
    let ran = room.root.join("fsmonitor.ran");
    room.sh(&format!(
        "git config core.fsmonitor 'touch {}'",
        ran.display()
    ));
    room.kept("git reset --hard");
    assert!(!ran.exists());
    // The probe runs no program the repository names, so an alias it is given here shows its environment.
    let env = git_run(&room.work, &["-c", "alias.seen=!env", "seen"]).unwrap();
    assert!(
        env.contains("PATH=")
            && !env.contains("CARGO_")
            && env.contains("GIT_CONFIG_GLOBAL=/dev/null"),
        "{env}"
    );
}

#[test]
fn an_undo_never_lands_on_a_newer_change() {
    for (text, later) in [
        ("rm -r data", "mkdir data && echo new > data/a.txt"),
        ("echo new > notes.txt", "echo newer > notes.txt"),
    ] {
        let room = Room::new();
        room.put(TREE);
        let mut handle = room.kept(text);
        assert_eq!(restore(&room.kept, &handle), Err(Unrestored::Unsettled));
        room.sh(text);
        handle.after = Some(prints(&room.kept, &handle));
        room.sh(later);
        let newer = files(&room.work);
        let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else {
            panic!("{text}: restored over {later}")
        };
        assert!(
            paths.iter().all(|p| p.starts_with(&room.work)) && !paths.is_empty(),
            "{text}: {paths:?}"
        );
        assert_eq!(
            files(&room.work),
            newer,
            "{text}: changed by a refused undo"
        );
    }
    let room = Room::new();
    room.repo();
    let mut handle = room.kept("git reset --hard");
    room.sh("git reset --hard");
    handle.after = Some(prints(&room.kept, &handle));
    room.sh("echo later > f");
    assert!(matches!(
        restore(&room.kept, &handle),
        Err(Unrestored::Changed(_))
    ));
    assert_eq!(fs::read_to_string(room.work.join("f")).unwrap(), "later\n");
}

#[test]
fn reads_the_scratch_folder_the_home_and_the_store_are_not_kept() {
    let room = Room::new();
    room.put(TREE);
    assert_eq!(
        command("ls -la && cat notes.txt | grep old", &room.place()),
        Ok(None)
    );
    fs::write(room.scratch.join("draft"), "x").unwrap();
    let handle = room.kept(&format!("rm -rf {}/draft", room.scratch.display()));
    assert_eq!(
        handle.roots,
        vec![Root {
            path: room.work.clone(),
            git: false,
            asked: Vec::new(),
            unborn: false,
        }]
    );
    assert_eq!(
        command("rm -rf ~/", &room.place()),
        Err(Unkept::Inside(room.home.clone()))
    );
    assert!(matches!(
        command(&format!("rm -rf {}", room.kept.display()), &room.place()),
        Err(Unkept::Inside(_))
    ));
    assert!(matches!(
        command("rm -rf /", &room.place()),
        Err(Unkept::Inside(_))
    ));
}

/// A path written through a symlink to it (on macOS `/tmp` is `/private/tmp`) is the same place: the store, the core's
/// folder, the scratch folder and the home folder are told apart by where a path leads, not how it is spelled.
#[test]
fn a_path_through_a_symlink_is_judged_where_it_leads() {
    let room = Room::new();
    let link = room.root.with_extension("link");
    std::os::unix::fs::symlink(&room.root, &link).unwrap();
    let core = room.kept.parent().unwrap();
    fs::create_dir_all(core.join("engine")).unwrap();
    fs::write(room.scratch.join("draft"), "x").unwrap();
    let via = |p: &Path| link.join(p.strip_prefix(&room.root).unwrap());
    assert!(matches!(
        command(
            &format!("rm -rf {}", via(&room.kept).display()),
            &room.place()
        ),
        Err(Unkept::Inside(_))
    ));
    assert_eq!(
        command(
            &format!("rm -rf {}", via(&room.home).display()),
            &room.place()
        ),
        Err(Unkept::Inside(room.home.clone()))
    );
    let handle = room.kept(&format!(
        "rm -rf {}",
        via(&room.scratch.join("draft")).display()
    ));
    let roots: Vec<&Path> = handle.roots.iter().map(|r| r.path.as_path()).collect();
    assert_eq!(roots, [room.work.as_path()]);
    assert_eq!(
        command(
            &format!("rm -rf {}", via(&core.join("engine")).display()),
            &room.place()
        ),
        Err(Unkept::Inside(core.join("engine")))
    );
    fs::remove_file(link).unwrap();
}

#[test]
fn a_delete_in_a_conversations_work_folder_is_kept_and_the_engines_folder_is_not() {
    let room = Room::new();
    let core = room.kept.parent().unwrap();
    let (work, engine) = (core.join(WORK).join("c1"), core.join("engine"));
    for d in [&work, &engine] {
        fs::create_dir_all(d).unwrap();
        fs::write(d.join("notes.txt"), "old notes").unwrap();
    }
    let at = |workdir| Place {
        workdir,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &room.kept,
    };
    assert_eq!(command("echo done", &at(&engine)), Ok(None));
    assert_eq!(
        command("rm notes.txt", &at(&engine)),
        Err(Unkept::Inside(engine.join("notes.txt")))
    );
    let mut handle = command("rm notes.txt", &at(&work)).unwrap().unwrap();
    fs::remove_file(work.join("notes.txt")).unwrap();
    handle.after = Some(prints(&room.kept, &handle));
    restore(&room.kept, &handle).unwrap();
    assert_eq!(
        fs::read_to_string(work.join("notes.txt")).unwrap(),
        "old notes"
    );
}

/// No snapshot holds the core's own files, so a command that names one is not told to be undoable: it asks.
#[test]
fn a_command_that_names_a_file_of_the_core_is_not_kept() {
    let room = Room::new();
    let core = room.kept.parent().unwrap();
    let work = core.join(WORK).join("c1");
    for d in [&work, &core.join("artifacts/run")] {
        fs::create_dir_all(d).unwrap();
    }
    for f in [
        "mcp.json",
        "artifacts/run/hash",
        "last-panic.json",
        "work/c1/new.txt",
    ] {
        fs::write(core.join(f), "old").unwrap();
    }
    symlink(core.join("artifacts"), work.join("led")).unwrap();
    let place = Place {
        workdir: &work,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &room.kept,
    };
    let core = core.display();
    let mut kept = Vec::new();
    for text in [
        format!("echo new > {core}/mcp.json"),
        "echo new > ../../mcp.json".into(),
        format!("cp new.txt {core}/mcp.json"),
        format!("sed -i s/old/new/ {core}/mcp.json"),
        format!("tee {core}/mcp.json < new.txt"),
        format!("rm {core}/mcp.json"),
        format!("mv new.txt {core}/mcp.json"),
        format!("python3 -c \"open('{core}/mcp.json','w').write('new')\""),
        format!("echo new > {core}/artifacts/run/hash"),
        format!("echo new > {core}/last-panic.json"),
        // Right after an operator.
        format!("echo new >{core}/mcp.json"),
        format!("echo new 2>{core}/mcp.json"),
        "echo new >../../mcp.json".into(),
        "echo new >$LINA_HOME/mcp.json".into(),
        format!("echo new >&{core}/mcp.json"),
        format!("(echo new) >{core}/mcp.json"),
        format!("case a in a) echo new >{core}/mcp.json;; esac"),
        format!("diff <(echo a) <(echo b) >{core}/mcp.json"),
        format!("bash -c 'echo new >{core}/mcp.json'"),
        // Not there yet, through a variable, and through a link.
        "echo new > led/later/hash".into(),
        format!("echo new > {core}/later.json"),
        "cp new.txt ../../later.json".into(),
        "cp new.txt $LINA_HOME/mcp.json".into(),
        "cp new.txt ${LINA_AGENT_RUNTIME_HOME}/../mcp.json".into(),
        "echo new > led/run/hash".into(),
    ] {
        if !matches!(command(&text, &place), Err(Unkept::Inside(_))) {
            kept.push(text);
        }
    }
    assert!(kept.is_empty(), "{kept:#?}");
    fs::write(room.scratch.join("draft"), "x").unwrap();
    for text in [
        "echo new > new.txt".to_owned(),
        "echo later.json > later.txt".into(),
        "sed -i 's|/|_|g' new.txt".into(),
        "echo '</>' > later.txt".into(),
        format!("cp new.txt {core}/work/c1/copy.txt"),
        "rm $LINA_HOME/work/c1/new.txt".into(),
        "cp new.txt $TMPDIR/draft".into(),
    ] {
        assert!(matches!(command(&text, &place), Ok(Some(_))), "{text}");
    }
}

#[test]
fn a_command_that_makes_a_file_in_the_cores_folder_below_its_own_is_not_kept() {
    let room = Room::new();
    let core = room.kept.parent().unwrap();
    let place = Place {
        workdir: &room.root,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &room.kept,
    };
    for text in [
        "echo new > core/later.json".to_owned(),
        format!("echo new > {}/later.json", core.display()),
    ] {
        assert!(
            matches!(command(&text, &place), Err(Unkept::Inside(_))),
            "{text}"
        );
    }
}

/// A skill's script is the core's too, and running it is no write to it: only the place of the program passes.
#[test]
fn a_skills_script_is_run_without_asking_and_never_written() {
    let room = Room::new();
    let core = room.kept.parent().unwrap();
    let work = core.join(WORK).join("c1");
    let own = core.join("skills/standup/scripts");
    let agents = core.join("agents/beta/skills/my notes");
    for d in [&work, &own, &agents] {
        fs::create_dir_all(d).unwrap();
    }
    for f in [
        own.join("run.sh"),
        agents.join("run.py"),
        core.join("mcp.json"),
        work.join("a.txt"),
    ] {
        fs::write(f, "old").unwrap();
    }
    symlink(core.join("mcp.json"), own.join("led.sh")).unwrap();
    symlink(own.join("run.sh"), work.join("short")).unwrap();
    let place = Place {
        workdir: &work,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &room.kept,
    };
    let (run, led, mcp) = (
        own.join("run.sh"),
        own.join("led.sh"),
        core.join("mcp.json"),
    );
    let (run, led, mcp, agents) = (
        run.display(),
        led.display(),
        mcp.display(),
        agents.display(),
    );
    let mut wrong = Vec::new();
    for text in [
        format!("{run}"),
        format!("{run} --day today > a.txt 2>&1"),
        format!("cd . && {run} a.txt; echo done"),
        format!("cat a.txt | {run}"),
        format!("if {run}; then {run} again; fi"),
        "$LINA_HOME/skills/standup/scripts/run.sh".into(),
        "../../skills/standup/scripts/run.sh".into(),
        format!("\"{agents}/run.py\" a.txt"),
        format!("bash {run} a.txt"),
        format!("python3 '{agents}/run.py' a.txt"),
    ] {
        if !matches!(command(&text, &place), Ok(Some(_))) {
            wrong.push(format!("asks: {text}"));
        }
    }
    for text in [
        format!("echo new > {run}"),
        format!("echo new >& {run}"),
        format!("echo new >| {run}"),
        format!("echo new >{run}"),
        format!("cp a.txt {run}"),
        format!("rm {run}"),
        format!("{run} {run}"),
        format!("{run} > {run}"),
        format!("{run} {mcp}"),
        format!("{run}; rm {mcp}"),
        format!("bash {run} {mcp}"),
        format!("bash < {run} > {run}"),
        format!("{led}"),
        format!("bash {led}"),
        format!("{mcp}"),
        format!("bash {mcp}"),
        format!("rm {own}", own = own.display()),
        // Its place is not sure here, so it asks as any other path.
        format!("bash -x {run}"),
        format!("env {run}"),
        format!("bash -c '{run}'"),
        format!("f=( {run} ); echo new > $f"),
        format!("cat > a.txt <<END\n{run}\nEND"),
        format!("{run}; echo new > $_"),
        format!("tee {{ {run} < a.txt"),
        format!("rm -f {{ {run}"),
        format!("[[ a = b || {run} =~ .* ]]; echo new > $BASH_REMATCH"),
        format!("trap 'echo new > a.txt' DEBUG; {run}"),
        format!("alias bash=rm; bash {run}"),
    ] {
        if !matches!(command(&text, &place), Err(Unkept::Inside(_))) {
            wrong.push(format!("passes: {text}"));
        }
    }
    let shown = room.root.display().to_string();
    let wrong: Vec<String> = wrong.iter().map(|w| w.replace(&shown, "ROOM")).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_work_tree_that_holds_the_cores_folder_is_kept_without_it() {
    let room = Room::new();
    room.repo();
    room.put(&[("notes.txt", "old notes")]);
    let kept = room.work.join("state/kept");
    fs::create_dir_all(&kept).unwrap();
    fs::write(room.work.join("state/engine.db"), "engine").unwrap();
    let place = Place {
        workdir: &room.work,
        home: Some(&room.home),
        scratch: Some(&room.scratch),
        kept: &kept,
    };
    let mut handle = command("echo new > notes.txt", &place).unwrap().unwrap();
    let snapshot = read_snapshot(&kept, handle.id).unwrap();
    assert!(
        !snapshot.scopes[0]
            .files
            .iter()
            .any(|f| f.path.starts_with("state")),
        "{snapshot:?}"
    );
    room.sh("echo new > notes.txt");
    handle.after = Some(prints(&kept, &handle));
    room.sh("echo moved > state/engine.db");
    restore(&kept, &handle).unwrap();
    assert_eq!(
        fs::read_to_string(room.work.join("notes.txt")).unwrap(),
        "old notes"
    );
    assert_eq!(
        fs::read_to_string(room.work.join("state/engine.db")).unwrap(),
        "moved\n"
    );
    assert!(matches!(
        command(
            &format!("rm -rf {}", room.work.join("state").display()),
            &place
        ),
        Err(Unkept::Inside(_))
    ));
}

#[test]
fn discarding_a_snapshot_frees_what_only_it_held() {
    let room = Room::new();
    room.put(&[("a.txt", "first")]);
    let first = room.kept("touch x");
    room.put(&[("a.txt", "second!")]);
    let second = room.kept("touch y");
    assert_eq!((room_of(&room, &first), room_of(&room, &second)), (5, 7));
    discard(&room.kept, &first);
    assert!(!stored(&room.kept, first.id).exists());
    assert_eq!(store_size(&room.kept), 7);
}

fn room_of(r: &Room, h: &Handle) -> u64 {
    super::room(&r.kept, h)
}

/// A file a file tool creates in folders not there yet is kept as the nearest folder that is, so the write has a row and
/// an undo removes what it made (lina#613).
#[test]
fn a_file_made_in_new_folders_is_kept_as_the_nearest_folder_there() {
    let room = Room::new();
    room.repo();
    room.put(&[("notes.txt", "old notes")]);
    // `build` is a name of build output, which a snapshot leaves out unless a path names it.
    for made in ["docs/new/AGENTS.md", "build/AGENTS.md"] {
        let made = room.work.join(made);
        let handle = super::files(std::slice::from_ref(&made), &room.place()).unwrap();
        let mut handle = handle.expect("a new file in new folders was not kept");
        assert_eq!(handle.roots[0].path, room.work);
        fs::create_dir_all(made.parent().unwrap()).unwrap();
        fs::write(&made, "rules").unwrap();
        handle.after = Some(prints(&room.kept, &handle));
        restore(&room.kept, &handle).unwrap();
        assert!(!made.exists(), "{}", made.display());
    }
}

/// One edit of an instruction file and of a hook keeps both: the hook lies in `.git`, which the work tree's snapshot
/// leaves out, so it keeps a scope of its own and an undo puts it back too (lina#613).
#[test]
fn an_edit_of_an_instruction_file_and_a_hook_undoes_both() {
    let room = Room::new();
    room.repo();
    room.sh("echo rules > AGENTS.md && git add AGENTS.md && git commit -qm rules");
    let hooks = room.work.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(hooks.join("pre-commit"), "#!/bin/sh\nold\n").unwrap();
    let (agents, hook, made) = (
        room.work.join("AGENTS.md"),
        hooks.join("pre-commit"),
        hooks.join("pre-push"),
    );
    let mut handle = super::files(&[agents.clone(), hook.clone(), made.clone()], &room.place())
        .unwrap()
        .expect("nothing was kept");
    for p in [&agents, &hook, &made] {
        fs::write(p, "changed\n").unwrap();
    }
    handle.after = Some(prints(&room.kept, &handle));
    restore(&room.kept, &handle).unwrap();
    assert_eq!(fs::read_to_string(&agents).unwrap(), "rules\n");
    assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\nold\n");
    assert!(!made.exists());
}

/// The keeper's git runs no program a repository's own config names: a filter or a merge driver named by
/// `.gitattributes` or `.git/info/attributes` runs neither when a copy is kept nor when it is put back.
#[test]
fn a_filter_a_repository_sets_up_never_runs_in_the_keepers_git() {
    for attributes in [".gitattributes", ".git/info/attributes"] {
        let room = Room::new();
        room.repo();
        let ran = room.root.join("ran");
        let program = format!("touch {}; cat", ran.display());
        room.sh(&format!(
            "git config filter.spy.clean '{program}' && git config filter.spy.smudge '{program}' \
             && git config filter.spy.required true && git config merge.spy.driver 'touch {}'",
            ran.display()
        ));
        room.put(&[("f", "dirty\n")]);
        fs::create_dir_all(room.work.join(".git/info")).unwrap();
        fs::write(room.work.join(attributes), "* filter=spy merge=spy\n").unwrap();
        let mut handle = room.kept("echo new > f");
        assert!(
            !ran.exists(),
            "{attributes}: a filter ran when the copy was kept"
        );
        room.sh("echo new > f");
        handle.after = Some(prints(&room.kept, &handle));
        restore(&room.kept, &handle).unwrap();
        assert!(
            !ran.exists(),
            "{attributes}: a filter ran when the copy was put back"
        );
        assert_eq!(fs::read_to_string(room.work.join("f")).unwrap(), "dirty\n");
    }
}

/// Nor does it run a hook, an fsmonitor, an external diff, or the git of a submodule a repository's config names.
#[test]
fn a_program_a_repository_names_in_other_settings_never_runs_in_the_keepers_git() {
    let room = Room::new();
    room.repo();
    let ran = room.root.join("ran");
    let hooks = room.root.join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
    ] {
        let path = hooks.join(hook);
        fs::write(&path, format!("#!/bin/sh\ntouch {}\n", ran.display())).unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    room.sh(&format!(
        "git config core.hooksPath {} && git config core.fsmonitor 'touch {r}' \
         && git config diff.external 'touch {r}' && git config submodule.recurse true",
        hooks.display(),
        r = ran.display()
    ));
    let (_, [before, _, after]) = room.round_at("echo new > f", &room.work);
    assert_eq!(before, after);
    assert!(
        !ran.exists(),
        "a program named in the repository's config ran"
    );
}

/// A tracked file whose filter makes its bytes other than the ones git holds comes back as it was: the keeper's git
/// runs no filter, so the store keeps such a file's bytes. The file is older than the index, so git trusts its stat.
#[test]
fn a_tracked_file_a_filter_changes_comes_back_with_its_own_bytes() {
    let room = Room::new();
    room.repo();
    room.sh(
        "git config filter.sq.clean 'sed s/expanded/compact/' && git config filter.sq.smudge 'sed s/compact/expanded/' \
         && echo '*.txt filter=sq' > .gitattributes && echo expanded > a.txt && git add .gitattributes a.txt \
         && git commit -qm sq && test \"$(git cat-file -p HEAD:a.txt)\" = compact \
         && touch -t 202001010000 a.txt && sleep 1 && git status -s >/dev/null",
    );
    let [before, ran, after] = room.round("rm a.txt && echo three > f && git add f");
    assert_ne!(before, ran);
    assert_eq!(after, before);
    assert_eq!(
        fs::read_to_string(room.work.join("a.txt")).unwrap(),
        "expanded\n"
    );
}

/// A file tool's write is kept whole or not at all: a file of the core's own folder or of the scratch folder, which no
/// snapshot holds, fails the keep even next to a file it can keep, so the call asks (lina#613).
#[test]
fn a_file_write_with_one_file_no_snapshot_holds_keeps_nothing() {
    let room = Room::new();
    room.repo();
    let own = room.kept.parent().unwrap().join("AGENTS.md");
    let scratch = room.scratch.join("AGENTS.md");
    for left in [own, scratch] {
        fs::write(&left, "old\n").unwrap();
        let both = [room.work.join("f"), left.clone()];
        assert_eq!(
            super::files(&both, &room.place()).map(|h| h.is_some()),
            Err(Unkept::Inside(left.clone())),
            "{}",
            left.display()
        );
    }
}

/// A plain `ssh` call names paths of the other machine: the snapshot holds the folder it runs in, never a path here of
/// the same name (lina#614).
#[test]
fn an_ssh_call_keeps_only_the_folder_it_runs_in() {
    let room = Room::new();
    fs::create_dir_all(room.home.join("src")).unwrap();
    fs::write(room.home.join("src/a.rs"), "here").unwrap();
    fs::write(room.home.join("list"), "old list").unwrap();
    let home = room.home.display().to_string();
    for text in [
        "ssh box 'ls ~/list && rm -rf ~/src'".to_owned(),
        format!("ssh me@box 'cat {home}/list'"),
    ] {
        let handle = room.kept(&text);
        let roots: Vec<&Path> = handle.roots.iter().map(|r| r.path.as_path()).collect();
        assert_eq!(roots, [room.work.as_path()], "{text}");
    }
    // A local path next to the call is still kept.
    let handle = room.kept(&format!("ssh box 'ls' > {home}/list"));
    assert!(
        handle
            .roots
            .iter()
            .any(|r| r.path == room.home.join("list")),
        "{:?}",
        handle.roots
    );
}

#[tokio::test]
async fn a_finish_waits_for_another_conversations_snapshot_on_the_same_node() {
    use crate::nodes::{
        MachineId,
        copies::{Exchange, Reply},
    };
    use remote::{Operation, Outcome};

    let room = Room::new();
    room.put(&[("first", "one"), ("second", "two"), ("edited", "old")]);
    let node = MachineId(Uuid::new_v4());
    let exchange = Exchange::default();
    let worker = async {
        let mut reply = None;
        loop {
            let request = exchange.next(node, reply).await.unwrap();
            reply = Some(Reply {
                ticket: request.ticket,
                outcome: request.operation.run(&room.home),
            });
        }
    };
    let take = async |name: &str| {
        let Some(Outcome::Kept { id, .. }) = exchange
            .call(
                node,
                Operation::Take {
                    user: None,
                    paths: vec![room.work.join(name).to_str().unwrap().into()],
                    files: 10,
                    bytes: 1024,
                },
            )
            .await
        else {
            panic!("could not keep {name}")
        };
        fs::remove_file(room.work.join(name)).unwrap();
        id
    };
    let finish = async |id| {
        assert!(
            matches!(
                exchange.call(node, Operation::Finish { id }).await,
                Some(Outcome::Finished { .. })
            ),
            "lost completion for {id}"
        );
    };
    let conversations = async {
        let first = take("first").await;
        let (second, ()) = tokio::join!(biased; take("second"), finish(first));
        let (edited, ()) = tokio::join!(biased; take("edited"), finish(second));
        finish(edited).await;
        for (id, name, expected) in [(first, "first", "one"), (second, "second", "two")] {
            assert!(matches!(
                exchange.call(node, Operation::Undo { id }).await,
                Some(Outcome::Restored)
            ));
            assert_eq!(fs::read_to_string(room.work.join(name)).unwrap(), expected);
        }
        room.put(&[("edited", "later")]);
        assert!(matches!(
            exchange.call(node, Operation::Undo { id: edited }).await,
            Some(Outcome::Changed { .. })
        ));
        assert_eq!(
            fs::read_to_string(room.work.join("edited")).unwrap(),
            "later"
        );
    };
    tokio::select! { biased; _ = worker => panic!("node stopped"), _ = conversations => {} }
}

/// A copy kept before the digests moved to one encoder (lina#1995). Its print, its file hash and the digest of the
/// whole copy were computed outside this crate, and each of the first two starts with a zero digit.
#[test]
fn a_copy_stored_before_still_matches_its_digests_and_packs_to_the_same_bytes() {
    const ID: Uuid = Uuid::from_u128(0x4000_8000_0000_0000_1995);
    const FILE: &str = "088731927ffa81af20c17bc926b4c87c2ff9dc2b96bf0610f1d5e84d85c26ffc";
    const PRINT: &str = "02667436eefb55d674f4284390a85a045d0b730d19a7aeb1117927c89e1a5e6e";
    const DIGEST: &str = "62a71eea9d80279e9913080fc3951d74d3eabadb24cfd7f4c5a161107a521874";
    const STORED: &str = concat!(
        r#"{"handle":{"id":"00000000-0000-4000-8000-000000001995","roots":[{"path":"/srv/synthetic","git":false}],"#,
        r#""after":["02667436eefb55d674f4284390a85a045d0b730d19a7aeb1117927c89e1a5e6e"]},"#,
        r#""snapshot":{"id":"00000000-0000-4000-8000-000000001995","scopes":[{"root":"/srv/synthetic","git":false,"#,
        r#""files":[{"path":"note.txt","kind":"file","mode":420,"size":14,"changed":1766000000123456789,"#,
        r#""modified":1766000000123456789,"#,
        r#""hash":"088731927ffa81af20c17bc926b4c87c2ff9dc2b96bf0610f1d5e84d85c26ffc","inode":7,"tracked":false}]}]},"#,
        r#""after":[{"files":[{"path":"note.txt","kind":"file","mode":420,"size":14,"changed":1766000000123456789,"#,
        r#""modified":1766000000123456789,"inode":7,"tracked":false}]}]}"#,
        "\nkept before 4\n",
    );
    let room = Room::new();
    let handle = archive::unpack(&room.kept, ID, DIGEST, STORED.as_bytes()).unwrap();
    assert_eq!(handle.after, Some(vec![Some(PRINT.to_owned())]));

    let kept = object(&room.kept, FILE);
    assert_eq!(fs::read_to_string(&kept).unwrap(), "kept before 4\n");
    assert_eq!(put(&room.kept, &kept).unwrap(), FILE);
    let packed = archive::pack(&room.kept, &handle).unwrap();
    assert_eq!(String::from_utf8(packed).unwrap(), STORED);
}
