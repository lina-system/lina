//! The journals of the runs: `journals/<task>/<run>.jsonl` in the node's folder, beside `tasks/`. No run is given that
//! folder. Nodes before lina#2744 kept them in the tasks' folders; [`bring`] moves those once.

use std::ffi::OsStr;
use std::io;
use std::iter;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FileType, Mode};
use uuid::Uuid;

use crate::disk::{self, UnlockOnDrop, shut};
use crate::folder::{Dir, FILE_MAX};

pub const JOURNALS: &str = "journals";
/// The file in [`JOURNALS`] that says the move is finished.
const MOVED: &str = "moved";
/// The name of a journal in its run's folder before the move.
const OLD: &str = "session.jsonl";
const PRIVATE: Mode = Mode::from_raw_mode(0o600);
/// Provisional: how long the move waits in all for tasks that another process holds.
const WAIT: Duration = Duration::from_secs(30);

/// The folder for the journals of `task`.
pub fn of(node: &Path, task: Uuid) -> io::Result<Dir> {
    Dir::open(node, "")?
        .private(JOURNALS)?
        .private(task.to_string())
}

/// Moves the journals of an older version out of the tasks' folders, before this node takes or starts a run. Once that is
/// finished, nothing in a task's folder is a journal any more. A run could put anything below `tasks/`, so what is no
/// plain file on a plain path there stays and is named in the node's output. The node's folder and `tasks/` can be links
/// the operator made. Anything else, such as a link at `journals/` or a task that another process holds, stops the start,
/// and the next one goes on with the move.
pub fn bring(folder: &Path) -> io::Result<()> {
    bring_within(folder, WAIT)
}

fn bring_within(folder: &Path, wait: Duration) -> io::Result<()> {
    let node = Dir::open(folder, "")?;
    let journals = node
        .private(JOURNALS)
        .map_err(|e| io::Error::other(format!("{JOURNALS}/: {e}")))?;
    if journals.kind(MOVED)?.is_some() {
        return Ok(());
    }
    node.file()?.sync_all()?;
    if node.kind("tasks")?.is_some() {
        let tasks = Dir::open(&folder.join("tasks"), "")?;
        let until = Instant::now() + wait;
        for task in tasks.names()? {
            if task.to_str().is_some_and(is_id) {
                stays(
                    Path::new(&task),
                    bring_task(&tasks, &journals, &task, until),
                )?;
            }
        }
    }
    journals.write_with(MOVED, b"", PRIVATE)?;
    journals.file()?.sync_all()
}

/// Whether `name` is an ID as the node writes it. A run can make a folder of any name, and one the node never makes must
/// not count: with the ending of a journal it can be too long for a file.
fn is_id(name: &str) -> bool {
    Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
}

/// Whether `name` is the ID of a run, also of one that was set aside for a later claim.
fn is_run(name: &str) -> bool {
    let (id, claim) = name.split_once(".before-").unzip();
    let made = |claim: &str| claim.parse::<i64>().is_ok_and(|n| n.to_string() == claim);
    is_id(id.unwrap_or(name)) && claim.is_none_or(made)
}

/// Names what was not moved at `at` in `tasks`, and passes on an error that has to stop the start.
fn stays(at: &Path, moved: io::Result<Option<&str>>) -> io::Result<()> {
    let why = match moved {
        Ok(None) => return Ok(()),
        Ok(Some(why)) => why.to_owned(),
        Err(e) if shut(&e) => e.to_string(),
        Err(e) if e.raw_os_error().is_some() => {
            return Err(io::Error::other(format!("tasks/{}: {e}", at.display())));
        }
        Err(e) => return Err(e),
    };
    eprintln!(
        "lina-node: no run journal was moved from tasks/{}: {why}. What is there counts as no journal",
        at.display()
    );
    Ok(())
}

/// Gives the reason when the task's journals stay where they are.
fn bring_task(
    tasks: &Dir,
    journals: &Dir,
    task: &OsStr,
    until: Instant,
) -> io::Result<Option<&'static str>> {
    let Some(folder) = tasks.folder(task)? else {
        return Ok(Some("it is no folder"));
    };
    let mut held = Vec::new();
    // A node from before the lock on the folder locks only the log.
    for lock in iter::once(folder.file()?).chain(disk::log(&folder)) {
        while !crate::try_lock(&lock)? {
            if Instant::now() >= until {
                // Its journal may be sound, so it must not count as one that cannot be moved.
                return Err(io::Error::other(format!(
                    "another process still uses the task folder tasks/{}. Stop it, such as a second node on this folder, and start the node again",
                    task.display()
                )));
            }
            thread::sleep(Duration::from_millis(100));
        }
        held.push(UnlockOnDrop(lock));
    }
    for run in folder.names()? {
        if run.to_str().is_some_and(is_run) {
            let moved = bring_run(&folder, journals, task, &run);
            stays(&Path::new(task).join(&run), moved)?;
        }
    }
    Ok(None)
}

fn bring_run(
    folder: &Dir,
    journals: &Dir,
    task: &OsStr,
    run: &OsStr,
) -> io::Result<Option<&'static str>> {
    let Some(from) = folder.folder(run)? else {
        return Ok((folder.kind(run)?.is_some()).then_some("it is no folder"));
    };
    let old = match from.kind(OLD)? {
        None => return Ok(None),
        Some(FileType::RegularFile) => from.own(OLD)?,
        Some(_) => None,
    };
    let Some(old) = old else {
        return Ok(Some("session.jsonl is no plain file with one name"));
    };
    let len = old.metadata()?.len();
    if len > FILE_MAX {
        return Ok(Some("session.jsonl is too long"));
    }
    // A copy, because `tasks` can be on another disk, and a process a run left can have the old file open.
    let copy = || -> io::Result<()> {
        let to = journals.private(task)?;
        let mut name = run.to_owned();
        name.push(".jsonl");
        // Until the move is finished the old place counts, also when a start that was stopped made a copy: an older node
        // can have gone on with the run since.
        to.put(&name, PRIVATE, |new| {
            io::copy(&mut io::Read::take(old, len), new)?;
            new.sync_all()
        })?;
        to.file()?.sync_all()?;
        journals.file()?.sync_all()
    };
    // No run can cause an error there, so `stays` must not take it for one.
    copy().map_err(|e| io::Error::other(format!("{JOURNALS}/{}/: {e}", task.display())))?;
    if let Err(e) = from.unlink(OLD) {
        let at = Path::new(task).join(run);
        eprintln!(
            "lina-node: the run journal in tasks/{} was moved, but the old file could not be removed: {e}",
            at.display()
        );
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use lina_core::wire::worker::Journal;

    use super::*;
    use crate::folder::Folder;
    use crate::ready;
    use crate::test_support::{TempDir, write};

    /// Where a node before lina#2744 kept the journal of a run.
    fn old(node: &Path, task: Uuid, run: &str) -> PathBuf {
        node.join(format!("tasks/{task}/{run}/session.jsonl"))
    }

    fn new(node: &Path, task: Uuid, run: &str) -> PathBuf {
        node.join(format!("journals/{task}/{run}.jsonl"))
    }

    #[test]
    fn a_move_cut_at_any_step_goes_on_at_the_next_start() {
        let mut wrong = Vec::new();
        for cut in [
            "before the first copy",
            "in a copy",
            "after a copy",
            "between two journals",
            "before the finished mark",
        ] {
            let temp = TempDir::new("journals-cut");
            let (node, task) = (temp.path(), Uuid::new_v4());
            let run = Uuid::new_v4().to_string();
            let runs = [run.clone(), format!("{run}.before-2")];
            let text = |run: &str| format!("{{\"line\":\"{run}\"}}\n");
            let mut whole = runs.each_ref().map(|run| text(run));
            for run in &runs {
                write(&old(node, task, run), text(run));
            }
            let copy = |run: &str| write(&new(node, task, run), text(run));
            let moved = |run: &str| {
                copy(run);
                fs::remove_file(old(node, task, run)).unwrap();
            };
            match cut {
                "before the first copy" => {
                    fs::create_dir_all(node.join(format!("journals/{task}"))).unwrap();
                }
                "in a copy" => {
                    let part = format!("journals/{task}/.lina-node-{}", Uuid::new_v4());
                    write(&node.join(part), "{\"li");
                }
                "after a copy" => {
                    copy(&runs[0]);
                    // The move is not finished, so an older node can have gone on with the run since.
                    whole[0].push_str("{\"line\":\"later\"}\n");
                    write(&old(node, task, &runs[0]), &whole[0]);
                }
                "between two journals" => moved(&runs[0]),
                _ => runs.iter().for_each(|run| moved(run)),
            }
            ready(node).unwrap();
            let kept = runs
                .each_ref()
                .map(|r| fs::read_to_string(new(node, task, r)).ok());
            if kept != whole.map(Some) {
                wrong.push(format!("{cut}: the new place holds {kept:?}"));
                continue;
            }
            if runs.iter().any(|r| old(node, task, r).exists()) {
                wrong.push(format!("{cut}: an old file is left"));
            }
            // The move is finished now, so a file at the old place is no journal any more.
            let late = Uuid::new_v4().to_string();
            write(&old(node, task, &late), text(&late));
            ready(node).unwrap();
            if new(node, task, &late).exists() {
                wrong.push(format!("{cut}: a file put there after the move was moved"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn only_the_nodes_user_can_open_a_moved_journal() {
        let temp = TempDir::new("journals-mode");
        let (node, task, run) = (temp.path(), Uuid::new_v4(), Uuid::new_v4().to_string());
        let from = old(node, task, &run);
        write(&from, "");
        fs::set_permissions(&from, fs::Permissions::from_mode(0o666)).unwrap();
        ready(node).unwrap();
        let file = new(node, task, &run);
        let modes = file.ancestors().take(3).map(|at| {
            let found = fs::metadata(at);
            found.map(|m| m.permissions().mode() & 0o777).ok()
        });
        assert_eq!(
            modes.collect::<Vec<_>>(),
            [Some(0o600), Some(0o700), Some(0o700)]
        );
    }

    #[test]
    fn what_is_no_plain_file_on_a_plain_path_is_named_in_the_log_and_not_moved() {
        const CHILD: &str = "LINA_TEST_JOURNALS_CHILD";
        // The log goes to the process's own stderr, so the start runs in a child whose stderr is read.
        if let Some(node) = std::env::var_os(CHILD) {
            ready(Path::new(&node)).unwrap();
            return;
        }
        let temp = TempDir::new("journals-other");
        let node = temp.path().join("node");
        let run = Uuid::new_v4().to_string();
        let elsewhere = temp.path().join("elsewhere");
        let (other_run, other) = (
            elsewhere.join(&run),
            elsewhere.join(&run).join("session.jsonl"),
        );
        write(&other, "{\"line\":\"{}\"}\n");
        let lefts = [
            "a link at the task",
            "a file at the run",
            "a link at the run",
            "a link at the journal",
            "a folder at the journal",
            "a pipe at the journal",
            "a socket at the journal",
            "a second name of the journal",
            "a run without rights",
        ];
        let tasks = lefts.map(|left| {
            let task = Uuid::new_v4();
            let at = old(&node, task, &run);
            let dir = at.parent().unwrap();
            let above = dir.parent().unwrap();
            let made = match left {
                "a link at the task" => above.parent().unwrap(),
                "a file at the run" | "a link at the run" => above,
                _ => dir,
            };
            fs::create_dir_all(made).unwrap();
            match left {
                "a link at the task" => symlink(&elsewhere, above).unwrap(),
                "a file at the run" => fs::write(dir, "").unwrap(),
                "a link at the run" => symlink(&other_run, dir).unwrap(),
                "a link at the journal" => symlink(&other, &at).unwrap(),
                "a folder at the journal" => fs::create_dir(&at).unwrap(),
                "a pipe at the journal" => {
                    let made = Command::new("mkfifo").arg(&at).status().unwrap();
                    assert!(made.success());
                }
                "a socket at the journal" => {
                    // The path of a socket has to be short when it is made.
                    let short = std::env::temp_dir().join(&run[..13]);
                    std::os::unix::net::UnixListener::bind(&short).unwrap();
                    fs::rename(short, &at).unwrap();
                }
                "a second name of the journal" => {
                    // Not `other`: the links have to be refused for being links.
                    write(&elsewhere.join("named"), "{\"line\":\"{}\"}\n");
                    fs::hard_link(elsewhere.join("named"), &at).unwrap();
                }
                _ => {
                    fs::write(&at, "").unwrap();
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
                }
            }
            (left, task, dir.to_owned())
        });
        let plain = Uuid::new_v4();
        write(&old(&node, plain, &run), "{\"line\":\"{}\"}\n");
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("journals::tests::what_is_no_plain_file_on_a_plain_path_is_named_in_the_log_and_not_moved")
            .env(CHILD, &node)
            .output()
            .unwrap();
        let shut = &tasks.last().unwrap().2;
        let unreadable = fs::read_dir(shut).is_err();
        fs::set_permissions(shut, fs::Permissions::from_mode(0o700)).unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(unreadable, "set-up: the test's user can read any folder");
        assert!(
            out.status.success(),
            "one task keeps the node from starting: {log}"
        );
        let named = |task: Uuid| log.lines().any(|line| line.contains(&task.to_string()));
        let wrong: Vec<_> = tasks
            .iter()
            .filter(|(_, task, _)| !named(*task) || new(&node, *task, &run).exists())
            .map(|(left, ..)| left)
            .collect();
        assert!(
            wrong.is_empty(),
            "moved, or not named: {wrong:?} in the log:\n{log}"
        );
        assert!(!named(plain) && new(&node, plain, &run).exists());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{\"line\":\"{}\"}\n");
    }

    #[test]
    fn journals_are_moved_when_the_operator_linked_the_nodes_folder_and_tasks() {
        let temp = TempDir::new("journals-volume");
        let (disk, node) = (temp.path().join("disk"), temp.path().join("node"));
        let (task, run) = (Uuid::new_v4(), Uuid::new_v4().to_string());
        fs::create_dir_all(disk.join("node")).unwrap();
        fs::create_dir(disk.join("tasks")).unwrap();
        symlink(disk.join("node"), &node).unwrap();
        symlink(disk.join("tasks"), node.join("tasks")).unwrap();
        write(&old(&node, task, &run), "own");
        ready(&node).unwrap();
        let moved = fs::read_to_string(new(&node, task, &run)).ok();
        assert_eq!(moved.as_deref(), Some("own"));
        assert!(!old(&node, task, &run).exists());
    }

    #[test]
    fn no_link_in_the_new_place_is_followed() {
        for at in ["journals", "journals of the task"] {
            let temp = TempDir::new("journals-link");
            let (node, other) = (temp.path().join("node"), temp.path().join("other"));
            let (task, run) = (Uuid::new_v4(), Uuid::new_v4().to_string());
            // What a journal of the task, and one of a task that is gone, would be behind the link.
            let others = [
                format!("{run}.jsonl"),
                format!("{task}/{run}.jsonl"),
                format!("{}/a", Uuid::new_v4()),
            ];
            for name in &others {
                write(&other.join(name), "other");
            }
            write(&old(&node, task, &run), "own");
            let link = match at {
                "journals" => node.join("journals"),
                _ => node.join(format!("journals/{task}")),
            };
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&other, &link).unwrap();
            let started = ready(&node).map_err(|e| e.to_string());
            assert!(
                started.as_ref().is_err_and(|e| e.contains("journals/")),
                "{at}: {started:?}"
            );
            assert_eq!(
                fs::read_to_string(old(&node, task, &run)).unwrap(),
                "own",
                "{at}"
            );
            assert!(
                Folder::open(&node, task).is_err(),
                "{at}: a run was given the link"
            );
            assert!(crate::disk::sweep(&node, 0, 0, true).unwrap(), "{at}");
            assert!(
                !node.join(format!("tasks/{task}")).exists(),
                "set-up: the task was kept"
            );
            for name in &others {
                let left = fs::read_to_string(other.join(name)).ok();
                assert_eq!(
                    left.as_deref(),
                    Some("other"),
                    "{at}: changed behind the link: {name}"
                );
            }
        }
    }

    #[test]
    fn a_held_task_stops_the_start_and_its_journal_is_moved_and_read_once_it_is_free() {
        const CHILD: &str = "LINA_TEST_JOURNALS_HOLDER";
        // Another process holds the task until its input ends.
        if let Some(task) = std::env::var_os(CHILD) {
            let held = fs::File::open(task).unwrap();
            held.lock().unwrap();
            eprintln!("held");
            io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
            return;
        }
        // A node from before the lock on the folder locks only the log.
        for held in ["", crate::folder::LOG] {
            let temp = TempDir::new("journals-held");
            let (node, task, run) = (temp.path(), Uuid::new_v4(), Uuid::new_v4());
            let text = "{\"line\":\"{}\"}\n\"completed\"\n";
            write(&old(node, task, &run.to_string()), text);
            let folder = node.join(format!("tasks/{task}"));
            write(&folder.join(crate::folder::LOG), "");
            let mut holder = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("journals::tests::a_held_task_stops_the_start_and_its_journal_is_moved_and_read_once_it_is_free")
                .env(CHILD, folder.join(held))
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = String::new();
            BufReader::new(holder.stderr.take().unwrap())
                .read_line(&mut said)
                .unwrap();
            assert_eq!(said, "held\n", "set-up: the task is not held");
            let started = bring_within(node, Duration::ZERO).map_err(|e| e.to_string());
            drop(holder.stdin.take());
            assert!(holder.wait().unwrap().success());
            assert!(
                started
                    .as_ref()
                    .is_err_and(|e| e.contains(&task.to_string())),
                "a task held by its {held:?} was passed over: {started:?}"
            );
            assert!(old(node, task, &run.to_string()).exists());
            ready(node).unwrap();
            let folder = Folder::open(node, task).unwrap();
            let lines = Journal::completed_lines(&folder.journals().path().unwrap(), run);
            assert_eq!(lines.unwrap(), ["{}"], "the journal is lost");
        }
    }

    #[test]
    fn a_name_the_node_never_makes_is_no_run_and_does_not_stop_the_start() {
        let temp = TempDir::new("journals-names");
        let (node, task, run) = (temp.path(), Uuid::new_v4(), Uuid::new_v4());
        let made = [run.to_string(), format!("{run}.before-12")];
        // A file name holds 255 bytes, so the last two leave no room for the ending of a journal.
        let others = [
            format!("{run}.before-"),
            format!("{run}.before-x"),
            format!("{run}.before-+1"),
            format!("{run}.before-01"),
            run.simple().to_string(),
            format!("{run}.before-{}", "x".repeat(211)),
            format!("{run}.before-{}1", "0".repeat(210)),
        ];
        for name in made.iter().chain(&others) {
            write(&old(node, task, name), "own");
        }
        let no_task = node.join(format!("tasks/{task}.before-1/{run}/session.jsonl"));
        write(&no_task, "own");
        let started = ready(node).map_err(|e| e.to_string());
        assert!(
            started.is_ok(),
            "a name keeps the node from starting: {started:?}"
        );
        assert!(made.iter().all(|name| new(node, task, name).exists()));
        let moved: Vec<_> = others
            .iter()
            .filter(|name| !old(node, task, name).exists())
            .collect();
        assert!(moved.is_empty() && no_task.exists(), "moved: {moved:?}");
    }

    #[test]
    fn the_disk_check_never_makes_a_finished_move_start_again() {
        let temp = TempDir::new("journals-mark");
        let (node, task, run) = (temp.path(), Uuid::new_v4(), Uuid::new_v4().to_string());
        ready(node).unwrap();
        for entry in fs::read_dir(node.join("journals")).unwrap() {
            fs::create_dir_all(node.join("tasks").join(entry.unwrap().file_name())).unwrap();
        }
        write(&node.join("tasks/other/made"), "made");
        assert!(crate::disk::sweep(node, 0, 0, true).unwrap());
        assert!(
            !node.join("tasks/other").exists(),
            "set-up: nothing was removed"
        );
        write(&old(node, task, &run), "later");
        ready(node).unwrap();
        assert!(old(node, task, &run).exists() && !new(node, task, &run).exists());
    }

    #[test]
    fn a_task_folder_made_anew_starts_without_the_journals_of_the_one_before() {
        let temp = TempDir::new("journals-anew");
        let (node, task, run) = (temp.path(), Uuid::new_v4(), Uuid::new_v4().to_string());
        ready(node).unwrap();
        let journal = new(node, task, &run);
        write(&journal, "");
        drop(Folder::open(node, task).unwrap());
        assert!(
            !journal.exists(),
            "a journal outlived the folder of its task"
        );
        write(&journal, "");
        assert!(crate::test_support::opens(node, task));
        assert!(journal.exists(), "a journal went while its task was there");
    }
}
