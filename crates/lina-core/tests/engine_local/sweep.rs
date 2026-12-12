//! The folders an engine left under the core's home when it ended without closing its session (lina#736).

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::magpie::Magpie;
use super::support;
use super::{StandIn, alpha};

fn session(folder: &Path, age: Duration) {
    fs::create_dir_all(folder.join("local")).unwrap();
    fs::write(folder.join("local/0.log"), "a saved output").unwrap();
    let then = SystemTime::now() - age;
    for path in [
        folder.join("local/0.log"),
        folder.join("local"),
        folder.to_owned(),
    ] {
        File::open(path).unwrap().set_modified(then).unwrap();
    }
}

#[tokio::test]
async fn an_old_session_folder_goes_at_start_with_one_log_line_and_a_recent_one_stays() {
    let database = support::database("engine_sweep_sessions");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("engine-sweep", "sessions");
    let sessions = stand_in.home.join("engine/sessions");
    let (old, recent) = (
        sessions.join("2026-01-01T00-00-00-000Z_old"),
        sessions.join("2026-01-01T00-00-00-000Z_recent"),
    );
    session(&old, Duration::from_secs(7 * 24 * 3600));
    session(&recent, Duration::from_secs(60));
    let core = stand_in.core(&database, &magpie, &[]);
    core.logged("_old").await;
    assert!(!old.exists() && recent.join("local/0.log").exists());
    let said: Vec<_> = core
        .stderr()
        .into_iter()
        .filter(|line| line.contains("engine/sessions"))
        .collect();
    assert!(
        said.len() == 1 && said[0].contains("removed") && said[0].contains("_old"),
        "{said:?}"
    );
}
