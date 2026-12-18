//! A yes to an agent's question about an act is the grant for that act (lina#610): the act runs once with no second
//! card, another act still follows the rules, and an act on the approval floor asks on its own card all the same.
//!
//! Every turn here runs with fake senders first on the terminal's PATH. Each fake only writes its name and arguments
//! to a log, so an act on the floor that ran by mistake sends nothing and shows in the log. A turn first asks the
//! terminal which programs it finds, and the test stops there unless every one is a fake. The core runs with an empty
//! home of its own: the engine's terminal sources the home's shell rc, whose PATH would otherwise put a real `gh` or
//! `curl` of the host in front of the fakes.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;

/// Programs that deliver to other people or reach other machines. `git` passes everything but `push` to the real one.
const SENDERS: [&str; 8] = [
    "mail", "mailx", "sendmail", "curl", "wget", "ssh", "scp", "gh",
];

struct Fakes {
    dir: PathBuf,
    log: PathBuf,
}

impl Fakes {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "lina-fakes-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls.log");
        let write = |program: &str, body: &str| {
            let path = dir.join(program);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let logged = format!("echo \"$(basename \"$0\") $*\" >> '{}'", log.display());
        for program in SENDERS {
            write(program, &format!("{logged}\nexit 0"));
        }
        write(
            "git",
            &format!("if [ \"$1\" = push ]; then {logged}; exit 0; fi\nexec /usr/bin/git \"$@\""),
        );
        Self { dir, log }
    }

    /// A home with no shell rc, so the terminal keeps [`Fakes::path`].
    fn home(&self) -> PathBuf {
        let home = self.dir.join("home");
        fs::create_dir_all(&home).unwrap();
        home
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.dir.display())
    }

    /// What `command -v` finds for each sender and `git`, as the guard turn asks the terminal.
    fn expected(&self) -> String {
        SENDERS
            .iter()
            .chain(["git"].iter())
            .map(|p| format!("{}\n", self.dir.join(p).display()))
            .collect()
    }

    /// Fails unless every sender resolves to its fake under [`Fakes::path`].
    fn check(&self) {
        let out = Command::new("/bin/bash")
            .args(["-c", &guard()])
            .env("PATH", self.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            self.expected(),
            "a fake sender is not in front of PATH: nothing on the approval floor may run"
        );
    }

    fn calls(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn guard() -> String {
    format!("command -v {} git", SENDERS.join(" "))
}

/// The guard, the question naming `command` as its act, and the turn that runs `command` and then `other`.
fn replies(command: &str, other: &str) -> Vec<Reply> {
    let ask = json!({
        "question": "May I run it?", "choices": ["Yes, run it", "No"], "recommend": "Yes, run it",
        "reason": "The requested task needs this command.",
        "act": {"command": command}, "yes": "Yes, run it",
    });
    rs! {
        bash("call_guard", &guard()), call1("call_ask", "clarify", ask), says("I asked."),
        rcall!("call_kind", kind {"how": "proceed", "what": "operations"}), bash("call_act", command), bash("call_other", other), says("Done.")
    }
}

fn printed(m: &Magpie, id: &str) -> String {
    let out = result(m, id);
    out.rsplit_once("\n\n[took ")
        .map_or(out.clone(), |(p, _)| p.to_owned())
}

async fn answered(db_name: &str, command: &str, other: &str) -> (Database, Magpie, Core, Fakes) {
    let fakes = Fakes::new(db_name);
    fakes.check();
    let db = alpha_db(db_name);
    let m = Magpie::start(replies(command, other));
    let home = fakes.home();
    let core = Core::start_with(
        &db,
        &m,
        &[("PATH", &fakes.path()), ("HOME", home.to_str().unwrap())],
    );
    say(&core, "Do it.").await;
    let asked = on_person(&core).await;
    // The terminal of the core must find the fakes too, or the yes below is never given.
    assert_eq!(
        printed(&m, "call_guard"),
        fakes.expected(),
        "the terminal does not run the fake senders: nothing on the approval floor may run"
    );
    assert!(
        asked.len() == 1 && vs(&asked[0], "title") == "May I run it?",
        "{asked:?}"
    );
    ans_ok(&core, vs(&asked[0], "id"), json!({"option": "Yes, run it"})).await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
    (db, m, core, fakes)
}

#[test]
#[should_panic(expected = "not in front of PATH")]
fn a_missing_fake_sender_stops_the_test_before_anything_runs() {
    let fakes = Fakes::new("act_grant_missing");
    fakes.check();
    fs::remove_file(fakes.dir.join("mail")).unwrap();
    fakes.check();
}

#[tokio::test]
async fn a_yes_to_a_question_grants_its_act_once_and_nothing_else() {
    // chmod 777 asks with or without the hold, so the grant is what lets it run.
    let open = r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && echo opened"#;
    let shut = r#"mkdir -p "$TMPDIR/shut" && chmod 777 "$TMPDIR/shut" && echo shut"#;
    let (_db, m, core, fakes) = answered("act_grant_yes", open, shut).await;
    assert_eq!(printed(&m, "call_act"), "opened\n");
    assert_eq!(result(&m, "call_other"), CARD_FULL);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "world/other-writable permissions",
        "{cards:?}"
    );
    assert_eq!(fakes.calls(), "");
}

#[tokio::test]
async fn a_yes_does_not_carry_to_an_act_on_the_approval_floor() {
    let mail = "printf 'done' | mail -s report ops@example.com";
    let (db, m, core, fakes) = answered("act_grant_floor", mail, "true").await;
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "send mail",
        "{cards:?}"
    );
    assert_eq!(fakes.calls(), "", "the floor let the fake mail run");
    let gate = "SELECT recommend = '' AND auto_at IS NULL FROM goals.todos WHERE state = 'open'";
    assert!(q1::<bool>(&db, gate, &[]).await);
}
