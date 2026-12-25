#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use uuid::Uuid;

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
                    // The copy was whole, so what is written to the old file after it does not count.
                    write(&old(node, task, &runs[0]), "{\"line\":\"later\"}\n");
                }
                "between two journals" => moved(&runs[0]),
                _ => runs.iter().for_each(|run| moved(run)),
            }
            ready(node).unwrap();
            let kept = runs
                .each_ref()
                .map(|r| fs::read_to_string(new(node, task, r)).ok());
            if kept != runs.each_ref().map(|r| Some(text(r))) {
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
                "a second name of the journal" => fs::hard_link(&other, &at).unwrap(),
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
        fs::set_permissions(shut, fs::Permissions::from_mode(0o700)).unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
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
