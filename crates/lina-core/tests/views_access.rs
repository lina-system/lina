//! What Permissions allows an agent on a Desk file (lina#26), on a real store and a real forge.

mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use lina_core::forge::{Author, Change, Forge, Git};
use lina_core::permissions::desk::DeskAccess;
use lina_core::store::Store;
use lina_core::views::{Access, Can, FileRef};
use support::Database;

struct Desk {
    _database: Database,
    store: Store,
    forge: Git,
}

impl Desk {
    async fn new(name: &str) -> Self {
        let database = support::database(&format!("views_access_{name}"));
        for agent in ["alpha", "beta"] {
            database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
        }
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("views-access-{name}"));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("forge");
        fs::create_dir_all(&dir).unwrap();
        for repo in ["inbox", "album"] {
            let made = Command::new("git")
                .current_dir(&dir)
                .args(["init", "--quiet", "--bare", &format!("{repo}.git")])
                .status()
                .unwrap();
            assert!(made.success());
        }
        let url = format!("file://{}/{{repo}}.git", dir.display());
        Self {
            store: Store::connect(&database.app_dsn(), 2).await.unwrap(),
            forge: Git::new(&url, &root.join("home")),
            _database: database,
        }
    }
    fn access(&self) -> DeskAccess<'_> {
        DeskAccess {
            store: &self.store,
            forge: &self.forge,
        }
    }
    async fn change(&self, repo: &str, change: Change<'_>) {
        let owner = Author {
            name: "owner".into(),
            email: "owner@example.com".into(),
        };
        self.forge
            .commit(repo, change, &owner, "Save")
            .await
            .unwrap();
    }
    async fn save(&self, repo: &str, path: &str, bytes: &[u8]) -> FileRef {
        self.change(repo, Change::Write(&[(path.to_owned(), bytes.to_vec())]))
            .await;
        FileRef {
            repo: repo.to_owned(),
            path: path.to_owned(),
        }
    }
    async fn remove(&self, file: &FileRef, bytes: &[u8]) {
        self.change(
            &file.repo,
            Change::Remove(&[(file.path.clone(), bytes.to_vec())]),
        )
        .await;
    }
    async fn may(&self, agent: &str, file: &FileRef) -> (bool, bool) {
        let access = self.access();
        (
            access.may(agent, file, Can::Read).await,
            access.may(agent, file, Can::Edit).await,
        )
    }
}

#[tokio::test]
async fn an_allowance_is_for_one_agent_and_one_file_until_the_owner_takes_it_back() {
    let desk = Desk::new("grant").await;
    let notes = desk.save("album", "song/notes.json", b"[]\n").await;
    let other = desk.save("album", "song/budget.json", b"[]\n").await;
    assert_eq!(
        desk.may("beta", &notes).await,
        (false, false),
        "nothing is allowed until the owner says so"
    );

    assert!(
        desk.access()
            .allow("beta", &notes, Can::Read, "owner-phone")
            .await
            .unwrap()
    );
    assert_eq!(
        desk.may("beta", &notes).await,
        (true, false),
        "reading is not editing"
    );
    assert!(
        desk.access()
            .allow("beta", &notes, Can::Edit, "owner-phone")
            .await
            .unwrap()
    );
    assert_eq!(desk.may("beta", &notes).await, (true, true));
    assert_eq!(
        desk.may("beta", &other).await,
        (false, false),
        "another file of the same folder"
    );
    assert_eq!(
        desk.may("alpha", &notes).await,
        (false, false),
        "another agent"
    );

    // The file's content moves on: it is the same file, and the allowance holds.
    desk.save("album", "song/notes.json", b"[{\"id\": \"r_1\"}]\n")
        .await;
    assert_eq!(desk.may("beta", &notes).await, (true, true));

    assert!(desk.access().revoke("beta", &notes).await.unwrap());
    assert_eq!(desk.may("beta", &notes).await, (false, false));
    assert!(
        !desk.access().revoke("beta", &notes).await.unwrap(),
        "nothing was left to take back"
    );
    assert!(
        desk.access()
            .allow("beta", &notes, Can::Read, "owner-phone")
            .await
            .unwrap()
    );
    assert_eq!(desk.may("beta", &notes).await, (true, false));
}

#[tokio::test]
async fn another_file_at_the_same_path_and_a_moved_file_start_with_no_allowance() {
    let desk = Desk::new("born").await;
    let notes = desk.save("album", "song/notes.json", b"[]\n").await;
    assert!(
        desk.access()
            .allow("beta", &notes, Can::Edit, "owner-phone")
            .await
            .unwrap()
    );

    // The file goes, and a different file takes its path and even its bytes.
    desk.remove(&notes, b"[]\n").await;
    assert_eq!(
        desk.may("beta", &notes).await,
        (false, false),
        "a file that is not there"
    );
    assert!(
        !desk
            .access()
            .allow("beta", &notes, Can::Edit, "owner-phone")
            .await
            .unwrap()
    );
    desk.save("album", "song/notes.json", b"[]\n").await;
    assert_eq!(
        desk.may("beta", &notes).await,
        (false, false),
        "the old allowance passed to the new file"
    );

    // A file moved to another path or another repository is not the file that was allowed.
    assert!(
        desk.access()
            .allow("beta", &notes, Can::Edit, "owner-phone")
            .await
            .unwrap()
    );
    desk.remove(&notes, b"[]\n").await;
    let renamed = desk.save("album", "song/comments.json", b"[]\n").await;
    let moved = desk.save("inbox", "song/notes.json", b"[]\n").await;
    assert_eq!(desk.may("beta", &renamed).await, (false, false));
    assert_eq!(desk.may("beta", &moved).await, (false, false));
}

#[tokio::test]
async fn a_file_the_core_made_for_an_agents_view_is_that_agents_to_read_and_edit() {
    let desk = Desk::new("made").await;
    let data = desk
        .save("inbox", "views/view_7c2e91a04b6d/data/items.json", b"[]\n")
        .await;
    desk.access().made("alpha", &data).await;
    assert_eq!(desk.may("alpha", &data).await, (true, true));
    assert_eq!(desk.may("beta", &data).await, (false, false));
}
