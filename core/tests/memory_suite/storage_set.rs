//! What a backup set holds when something goes wrong around it: a second backup, a stop, a damaged earlier set, a link
//! to another disk, or a store that changes while the set is taken (lina#2225).

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use chrono::{Days, NaiveDate};
use lina_core::forge::{Author, BRAIN, Change, Forge as _, ForgeError, Git};
use lina_core::memory::forget::{Scope, TargetRef};
use lina_core::memory::pages::{self, AreaPageError, IndexError};
use lina_core::store::Store;
use rustix::process::{Pid, Signal, kill_process_group};

use crate::storage_restore::{FILM, Rig, sha};
use crate::{cli_err, cli_ok, git_cfg, read_json, store};

/// Runs what waits for another process, for a minute at most.
fn within_a_minute<T: Send + 'static>(wait: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, end) = mpsc::channel();
    std::thread::spawn(move || done.send(wait()));
    end.recv_timeout(Duration::from_secs(60)).unwrap()
}

/// A program that ends with the test when the test fails, and with it what it started: they are a process group.
struct Started(Child);

impl Started {
    fn new(command: &mut Command) -> Self {
        Self(command.process_group(0).spawn().unwrap())
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // Once it was waited for, its number can be another's.
        if let Ok(None) = self.0.try_wait() {
            let _ = kill_process_group(Pid::from_child(&self.0), Signal::KILL);
            let _ = self.0.wait();
        }
    }
}

/// `storage backup` with a `pg_dump` that runs `first` before the real one, once the backup has its snapshot.
fn backup_with(r: &Rig, first: &str) -> Command {
    let (bin, path) = (r.dir.join("bin"), std::env::var("PATH").unwrap());
    fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("pg_dump");
    let script = format!("#!/bin/sh\nPATH='{path}'\n{first}\nexec pg_dump \"$@\"\n");
    fs::write(&tool, script).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = r.backup_command();
    command.env("PATH", format!("{}:{path}", bin.display()));
    command
}

fn list(r: &Rig) -> String {
    cli_ok(&r.storage(&["storage", "list", r.backups().to_str().unwrap()]))
}

/// Makes the newest set the one of the day before.
fn a_day_passes(r: &Rig) -> PathBuf {
    let day: NaiveDate = r.day().parse().unwrap();
    let earlier = r.backups().join((day - Days::new(1)).to_string());
    fs::rename(r.set(), &earlier).unwrap();
    earlier
}

fn film(root: &std::path::Path) -> PathBuf {
    root.join("large-files/files").join(sha(FILM))
}

#[tokio::test]
async fn a_backup_waits_for_the_one_that_is_writing_the_same_folder() {
    let r = Rig::new("set_two_backups").await;
    let (held, go) = (r.dir.join("held"), r.dir.join("go"));
    ok! { Command::new("mkfifo").args([&held, &go]).status().unwrap().success() };
    let hold = format!(
        "echo held > '{}'; read -r _ < '{}'",
        held.display(),
        go.display()
    );
    let mut first = Started::new(&mut backup_with(&r, &hold));
    within_a_minute(move || fs::read(held).unwrap());

    let mut second = Started::new(r.backup_command().stderr(Stdio::piped()));
    let mut said = BufReader::new(second.0.stderr.take().unwrap());
    let (line, _said) = within_a_minute(move || {
        let mut line = String::new();
        said.read_line(&mut line).unwrap();
        (line, said)
    });
    within_a_minute(move || fs::write(go, "go\n").unwrap());
    let (first, second) = (first.0.wait().unwrap(), second.0.wait().unwrap());
    ok! { line.contains("this one starts after it"), "{line}" };
    ok! { first.success() && second.success() };
    // One set for the day, or one for each day when midnight came between the two.
    let listed = list(&r);
    let whole = |line: &str| {
        line.split_once('\t').is_some_and(|(day, holds)| {
            day.parse::<NaiveDate>().is_ok() && holds.starts_with("whole: ")
        })
    };
    ok! { !listed.is_empty() && listed.lines().all(whole), "{listed}" };
}

#[tokio::test]
async fn a_stop_while_a_set_is_replaced_leaves_one_to_restore() {
    let r = Rig::new("set_replaced").await;
    cli_ok(&r.backup());
    let beside = |end: &str| r.backups().join(format!("{}.{end}", r.day()));
    let taken = || read_json(&r.set().join("manifest.json"))["database"]["taken_at"].clone();
    // The old set cannot be removed: the new one has its name before anything of the old one goes.
    let (first, stuck) = (taken(), "files/skills/standup");
    let mode = |path: PathBuf, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(r.set().join(stuck), 0o555);
    cli_err(&r.same_day(|| r.backup()));
    ok! { taken() != first && !beside("partial").exists() };
    ok! { list(&r).contains(&format!("{}\twhole: ", r.day())) };
    mode(beside("replaced").join(stuck), 0o755);
    fs::remove_dir_all(beside("replaced")).unwrap();

    // The old set has made room and the new one has not taken its name yet.
    fs::rename(r.set(), beside("replaced")).unwrap();
    fs::create_dir(beside("partial")).unwrap();
    let listed = list(&r);
    ok! { listed.contains(&format!("{}\twhole: ", r.day())), "{listed}" };
    cli_ok(&r.restore());

    for _ in 0..2 {
        cli_ok(&r.same_day(|| r.backup()));
    }
    ok! { r.set().is_dir() && !beside("replaced").exists() && !beside("partial").exists() };
}

#[tokio::test]
async fn a_file_that_went_bad_in_an_earlier_set_is_copied_again() {
    let r = Rig::new("set_bad_copy").await;
    cli_ok(&r.backup());
    let earlier = a_day_passes(&r).join("files");
    let skill = "skills/standup/SKILL.md";
    fs::write(film(&earlier), vec![b'x'; FILM.len()]).unwrap();
    fs::write(earlier.join(skill), "STAND UP").unwrap();
    cli_ok(&r.backup());
    let files = r.set().join("files");
    eq! { fs::read(film(&files)).unwrap(), FILM };
    eq! { fs::read_to_string(files.join(skill)).unwrap(), "stand up" };
    // A copy that is still good is shared.
    let inode = |root: &PathBuf| fs::metadata(root.join("env")).unwrap().ino();
    eq! { inode(&files), inode(&earlier) };
}

#[tokio::test]
async fn a_set_with_a_cut_manifest_stops_neither_the_next_backup_nor_the_list() {
    let r = Rig::new("set_cut_manifest").await;
    cli_ok(&r.backup());
    fs::write(a_day_passes(&r).join("manifest.json"), "").unwrap();
    cli_ok(&r.backup());
    let listed = list(&r);
    let lines: Vec<_> = listed.lines().collect();
    ok! { lines.len() == 2 && lines[0].contains("not restorable: ") && lines[1].contains("\twhole: "), "{listed}" };
}

#[tokio::test]
async fn what_a_folder_on_another_disk_holds_is_in_the_set() {
    let r = Rig::new("set_links").await;
    let (home, disk) = (r.dir.join("home"), r.dir.join("disk"));
    fs::create_dir(&disk).unwrap();
    for (folder, name) in [("skills", "skills"), ("large-files/files", "films")] {
        fs::rename(home.join(folder), disk.join(name)).unwrap();
        symlink(disk.join(name), home.join(folder)).unwrap();
    }
    fs::create_dir_all(home.join("apps/one")).unwrap();
    symlink("apps/one", home.join("app")).unwrap();
    cli_ok(&r.backup());
    cli_ok(&r.restore());
    let new = r.new_home();
    eq! { fs::read_to_string(new.join("skills/daily/SKILL.md")).unwrap(), "stand up" };
    eq! { fs::read(film(&new)).unwrap(), FILM };
    ok! { !new.join("skills").is_symlink() && !new.join("large-files/files").is_symlink() };
    eq! { fs::read_link(new.join("app")).unwrap(), PathBuf::from("apps/one") };

    fs::remove_dir_all(disk.join("skills")).unwrap();
    let said = cli_err(&r.backup());
    ok! { said.contains("home/skills leads to "), "{said}" };
}

#[tokio::test]
async fn a_withdrawal_made_while_a_backup_runs_is_applied_in_its_restore() {
    let r = Rig::new("set_withdrawn").await;
    ex! { r.c, "INSERT INTO permissions.pairings (pairing_id, name, token_sha256, paired_at) VALUES (gen_random_uuid(), 'phone', '\\x01', now())" };
    let unpair = format!(
        "psql '{}' -qc 'UPDATE permissions.pairings SET removed_at = now(), token_sha256 = NULL' >&2 || exit 1",
        r.db.owner_dsn()
    );
    cli_ok(&backup_with(&r, &unpair).output().unwrap());
    cli_ok(&r.restore());
    let c = r.restored().await;
    eq! { cnt!(c, "permissions.pairings WHERE removed_at IS NULL"), 0 };
}

#[tokio::test]
async fn a_set_is_taken_again_when_a_file_it_names_goes_away_meanwhile() {
    let r = Rig::new("set_again").await;
    let (once, live) = (r.dir.join("once"), film(&r.dir.join("home")));
    let withdraw = format!(
        "[ -e '{0}' ] || {{ touch '{0}'; rm '{1}'; psql '{2}' -qc 'UPDATE talk.messages SET native = NULL' >&2 || exit 1; }}",
        once.display(),
        live.display(),
        r.db.owner_dsn()
    );
    let said = cli_ok(&backup_with(&r, &withdraw).output().unwrap());
    ok! { once.exists() && said.is_empty(), "{said}" };
    eq! { read_json(&r.set().join("manifest.json"))["lost_before"], serde_json::json!([]) };
}

#[tokio::test]
async fn a_worse_backup_of_the_same_day_leaves_the_better_one() {
    let r = Rig::new("set_worse").await;
    let live = film(&r.dir.join("home"));
    let kept = |n: u32| r.backups().join(format!("{}.{n}", r.day()));
    let shown = || -> Vec<String> {
        list(&r)
            .lines()
            .map(|l| l.split(':').next().unwrap().to_owned())
            .collect()
    };
    cli_ok(&r.backup());
    fs::remove_file(&live).unwrap();
    let out = r.same_day(|| r.backup());
    cli_ok(&out);
    let said = String::from_utf8_lossy(&out.stderr);
    ok! { said.contains(&format!("it stays: restore it as {}.1", r.day())), "{said}" };
    eq! { fs::read(film(&kept(1).join("files"))).unwrap(), FILM };

    // The same loss again is no new one, and a set without LINA_HOME cannot be restored by the command.
    cli_ok(&r.same_day(|| r.backup()));
    cli_ok(&r.same_day(|| {
        let mut bare = r.backup_command();
        bare.env_remove("LINA_HOME").output().unwrap()
    }));
    let day = r.day();
    eq! { shown(), [format!("{day}.1\twhole"), format!("{day}.2\twhole but for 1 files that were already lost"), format!("{day}\tdatabase and repositories only")] };
    cli_ok(&r.restore_set(&format!("{day}.1")));
    eq! { fs::read(film(&r.new_home())).unwrap(), FILM };

    // A stop between the two names left the good set under the one it has while it is replaced.
    fs::remove_dir_all(kept(2)).unwrap();
    fs::remove_dir_all(r.set()).unwrap();
    fs::rename(kept(1), r.backups().join(format!("{day}.replaced"))).unwrap();
    cli_ok(&r.same_day(|| r.backup()));
    eq! { fs::read(film(&kept(1).join("files"))).unwrap(), FILM };

    // Once a set has it all again, the others are not needed.
    fs::write(&live, FILM).unwrap();
    fs::set_permissions(&live, fs::Permissions::from_mode(0o600)).unwrap();
    cli_ok(&r.same_day(|| r.backup()));
    eq! { shown(), [format!("{}\twhole", r.day())] };
}

#[tokio::test]
async fn a_backup_without_a_repository_or_a_file_of_the_earlier_one_leaves_the_earlier_one() {
    let r = Rig::new("set_lacks").await;
    let (repo, away) = (r.dir.join("repos/brain.git"), r.dir.join("away"));
    let kept = |n: u32| r.backups().join(format!("{}.{n}", r.day()));
    let names = || {
        let found = fs::read_dir(r.backups()).unwrap();
        let mut names: Vec<_> = found
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(&r.day()))
            .collect();
        names.sort();
        names
    };
    let backup = || {
        let out = r.same_day(|| r.backup());
        cli_ok(&out);
        String::from_utf8(out.stdout).unwrap()
    };
    let lost = "lost\trepository\tbrain\n";

    // The references of a store that is not migrated yet are not checked, so only the two sets tell.
    let newest: String = q1!(r.c, "SELECT max(version) FROM public.schema_migrations");
    let rename = "UPDATE public.schema_migrations SET version = $2 WHERE version = $1";
    ex! { r.c, rename, newest, "0000-later" };
    eq! { backup(), "" };
    fs::rename(&repo, &away).unwrap();
    eq! { backup(), lost };
    ok! { kept(1).join("brain.bundle").is_file() && !r.set().join("brain.bundle").exists() };
    fs::remove_dir_all(r.backups()).unwrap();
    ex! { r.c, rename, "0000-later", newest };

    // A server that never had a Brain has lost none.
    eq! { backup(), "" };
    fs::rename(&away, &repo).unwrap();
    eq! { backup(), "" };
    eq! { names(), [r.day()] };

    // Each backup names it until it is back, and the set that has it stays.
    fs::rename(&repo, &away).unwrap();
    for _ in 0..2 {
        eq! { backup(), lost };
        eq! { names(), [r.day(), format!("{}.1", r.day())] };
        ok! { kept(1).join("brain.bundle").is_file() };
    }
    let listed = list(&r);
    ok! { listed.contains("\twhole but for 1 files or repositories that were already lost: "), "{listed}" };
    fs::rename(&away, &repo).unwrap();
    eq! { backup(), "" };
    eq! { names(), [r.day()] };

    // The store does not name an installation file, so that it is gone is no loss to tell of.
    let skill = "skills/standup/SKILL.md";
    fs::remove_file(r.dir.join("home").join(skill)).unwrap();
    for _ in 0..2 {
        eq! { backup(), "" };
        eq! { names(), [r.day(), format!("{}.1", r.day())] };
        ok! { kept(1).join("files").join(skill).is_file() };
    }
    fs::write(r.dir.join("home").join(skill), "stand up").unwrap();
    eq! { backup(), "" };
    eq! { names(), [r.day()] };
}

#[tokio::test]
async fn a_lost_brain_is_not_made_again_and_the_set_that_has_it_stays() {
    let r = Rig::new("set_lost_brain").await;
    let (s, forge) = (store(&r.db, 1).await, Git::new(&r.forge(), &r.dir));
    pages::sync(&s, &forge).await.unwrap();
    cli_ok(&r.backup());
    let repo = r.dir.join("repos/brain.git");
    fs::remove_dir_all(&repo).unwrap();

    let correct = async || {
        let (day, said) = ("2026-12-21", "see the film");
        let written = pages::append_area_line(&s, &forge, "Films", day, "alpha:film", said).await;
        match written {
            Err(AreaPageError::Index(IndexError::Forge(error))) => Some(error),
            _ => None,
        }
    };
    let missing = |error: Option<ForgeError>| matches!(error, Some(ForgeError::NoRepository(name)) if name == BRAIN);
    ok! { missing(correct().await) && !repo.exists() };
    let page = [("films.md".to_owned(), b"A page.".to_vec())];
    let write = Change::Write(&page);
    let written = forge.commit(BRAIN, write, &Author::core(), "A page").await;
    ok! { missing(written.err()) && !repo.exists() };

    let out = r.same_day(|| r.backup());
    eq! { cli_ok(&out), "lost\trepository\tbrain\n" };
    let kept = r.backups().join(format!("{}.1", r.day()));
    ok! { kept.join("brain.bundle").is_file() && !r.set().join("brain.bundle").exists() };

    // Forgetting a refined page takes the mark of the index with it, which nothing can write again now.
    ex! { r.c, "DELETE FROM memory.refine_marks WHERE refiner = 'index'" };
    ex! { r.c, "INSERT INTO memory.forgotten (kind, target_key, page_id, agent_id, person_ref) VALUES ('refinement', '1', 1, '*', 'person:owner')" };
    ok! { missing(correct().await) && !repo.exists(), "made again without the mark" };
}

/// A page of the Brain about `name`, with two lines.
fn person(name: &str, text: &str) -> (String, Vec<u8>) {
    let page = format!(
        "---\ntype: person\ntitle: {name}\n---\n\n{text}\n\n---\n\n## Timeline\n\
         - 2026-11-01 | {name} hides tea.\n- 2026-11-02 | {name} runs.\n"
    );
    (format!("people/{name}.md"), page.into_bytes())
}

async fn write(s: &Store, brain: &Git, pages: &[(String, Vec<u8>)]) {
    let write = Change::Write(pages);
    brain
        .commit(BRAIN, write, &Author::core(), "People")
        .await
        .unwrap();
    pages::sync(s, brain).await.unwrap();
}

async fn text_of(brain: &Git, name: &str) -> Option<String> {
    match brain.read(BRAIN, None, &format!("people/{name}.md")).await {
        Err(ForgeError::Missing) => None,
        found => Some(String::from_utf8(found.unwrap()).unwrap()),
    }
}

/// Puts the Brain of the newest set in place of the one that is there.
fn put_back(r: &Rig) {
    let (repo, bundle) = (r.dir.join("repos/brain.git"), r.set().join("brain.bundle"));
    fs::remove_dir_all(&repo).unwrap();
    let init = ["init", "-q", "--bare", "-b", "main", repo.to_str().unwrap()];
    git_cfg(&r.dir, &[], &init);
    let fetch = ["fetch", "-q", bundle.to_str().unwrap(), "+refs/*:refs/*"];
    git_cfg(&repo, &[], &fetch);
}

#[tokio::test]
async fn a_brain_put_back_from_a_backup_gives_back_nothing_that_was_forgotten() {
    let r = Rig::new("set_put_back").await;
    let (s, brain) = (store(&r.db, 1).await, Git::new(&r.forge(), &r.dir));
    let people = ["ivy", "oak", "ash", "elm", "yew"].map(|name| person(name, "First."));
    write(&s, &brain, &people).await;
    let forget = async |name: &str| {
        let (page, order) = (TargetRef::Page(name.into()), format!("Delete page:{name}."));
        r.forget(&s, &brain, page, Scope::Item, &order).await;
    };
    // Forgotten and made again before the backup, so what the backup has is the new page.
    forget("elm").await;
    write(&s, &brain, &[person("elm", "Another.")]).await;
    cli_ok(&r.backup());

    // The backup has an earlier version of this page than the one that is forgotten.
    write(&s, &brain, &[person("ivy", "Second.")]).await;
    forget("ivy").await;
    let (oak, order) = (
        TargetRef::Page("oak".into()),
        "Delete page:oak and all its history.",
    );
    r.forget(&s, &brain, oak, Scope::PageAndHistory, order)
        .await;
    let line: i64 = q1!(
        r.c,
        "SELECT line_id FROM memory.lines WHERE text = 'ash hides tea.'"
    );
    let order = format!("Forget line:{line}.");
    r.forget(&s, &brain, TargetRef::Line(line), Scope::Item, &order)
        .await;
    // Made again after the backup, which has the very file that was forgotten.
    forget("yew").await;
    write(&s, &brain, &[person("yew", "Another.")]).await;

    put_back(&r);
    ok! { text_of(&brain, "ivy").await.is_some() };
    pages::sync(&s, &brain).await.unwrap();
    eq! { text_of(&brain, "ivy").await, None, "a forgotten page is back" };
    let history = |name: &str| {
        let path = format!("people/{name}.md");
        let log = ["log", "--all", "--format=%H", "--", &path];
        git_cfg(&r.dir.join("repos/brain.git"), &[], &log)
    };
    ok! { history("oak").is_empty() && !history("ash").is_empty(), "a forgotten history is back" };
    let ash = text_of(&brain, "ash").await.unwrap();
    ok! { !ash.contains("hides tea") && ash.contains("ash runs."), "a forgotten line is back: {ash}" };
    let elm = text_of(&brain, "elm").await;
    ok! { elm.is_some_and(|text| text.contains("Another.")), "a page nobody forgot is gone" };
    eq! { text_of(&brain, "yew").await, None, "the forgotten file is back" };
    let slugs: Vec<String> =
        rows! { r.c, "SELECT slug FROM memory.pages WHERE path LIKE 'people/%' ORDER BY slug" };
    eq! { slugs, ["ash", "elm"] };
    eq! { cnt!(r.c, "memory.pending_repo_purges"), 0 };
}

#[tokio::test]
async fn a_brain_put_back_is_cleaned_before_a_correction_or_a_forget_uses_it() {
    let r = Rig::new("set_put_back_used").await;
    let (s, brain) = (store(&r.db, 1).await, Git::new(&r.forge(), &r.dir));
    let people = ["ivy", "ash"].map(|name| person(name, "First."));
    write(&s, &brain, &people).await;
    cli_ok(&r.backup());
    let page = |name: &str| TargetRef::Page(name.into());
    r.forget(&s, &brain, page("ivy"), Scope::Item, "Delete page:ivy.")
        .await;

    put_back(&r);
    let (day, said) = ("2026-12-21", "see the film");
    pages::append_area_line(&s, &brain, "Films", day, "alpha:film", said)
        .await
        .unwrap();
    eq! { text_of(&brain, "ivy").await, None, "back after a correction" };
    put_back(&r);
    r.forget(&s, &brain, page("ash"), Scope::Item, "Delete page:ash.")
        .await;
    eq! { text_of(&brain, "ivy").await, None, "back after a forget" };
}
