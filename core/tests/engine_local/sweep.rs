//! The files an engine's sessions keep under the core's home are removed by age (lina#736).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::magpie::Magpie;
use super::support;
use super::{StandIn, alpha, wait_until};

const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

fn put(file: &Path, age: Duration) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "a saved output").unwrap();
    File::open(file)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

fn old_folders(from: &Path, to: &Path) {
    let then = SystemTime::now() - WEEK;
    let mut folder: PathBuf = to.to_owned();
    while folder != from.parent().unwrap() {
        File::open(&folder).unwrap().set_modified(then).unwrap();
        folder.pop();
    }
}

#[tokio::test]
async fn an_old_file_goes_with_a_log_line_a_fresh_one_beside_it_stays_and_an_emptied_folder_goes() {
    let database = support::database("engine_sweep_sessions");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("engine-sweep", "sessions");
    let sessions = stand_in.home.join("engine/sessions");
    let (mixed, over) = (
        sessions.join("conversation-a"),
        sessions.join("conversation-b"),
    );
    let (old, fresh) = (mixed.join("local/0.log"), mixed.join("local/1.log"));
    let gone = over.join("local/0.log");
    put(&old, WEEK);
    put(&fresh, Duration::from_secs(60));
    put(&gone, WEEK);
    old_folders(&over, &over.join("local"));
    let core = stand_in.core(&database, &magpie, &[]);
    wait_until("the emptied folder is removed", async || {
        (!over.exists() && !old.exists()).then_some(())
    })
    .await;
    assert!(fresh.exists() && mixed.join("local").exists());
    let named = |said: &[String], file: &Path| {
        said.iter()
            .filter(|l| l.contains(&*file.to_string_lossy()) && l.contains("removed"))
            .count()
    };
    let said = wait_until("both removed files are logged", async || {
        let said: Vec<_> = core
            .stderr()
            .into_iter()
            .filter(|line| line.contains("engine/sessions"))
            .collect();
        (said.len() >= 2 && named(&said, &old) >= 1 && named(&said, &gone) >= 1).then_some(said)
    })
    .await;
    assert!(
        said.len() == 2 && named(&said, &old) == 1 && named(&said, &gone) == 1,
        "{said:?}"
    );
}
