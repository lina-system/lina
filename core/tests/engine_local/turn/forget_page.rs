//! A Brain page the person saved in the app and then forgot with all its history (lina#1933).

use std::process::Command;

use super::*;

const SECRET: &str = "people/quiet-harbor.md";
const KEPT: &str = "people/open-meadow.md";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn page(title: &str, text: &str) -> String {
    format!("---\ntype: person\ntitle: {title}\nperson: owner\n---\n\n{text}\n")
}

/// Sends a write as the owner's device does, with the version the app last read, and returns the commit it made.
async fn write(core: &Core, path: &str, request: reqwest::RequestBuilder) -> String {
    let file = format!("{}/desk/file?repo=brain&path={path}", api(core));
    let read = client()
        .get(file)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    let request = match read.headers().get("etag") {
        Some(tag) => request.header("if-match", tag),
        None => request.header("if-none-match", "*"),
    };
    let (status, body) =
        exchange(request.header("x-forwarded-for", crate::server::OWNER_ADDRESS)).await;
    assert_eq!(status, 200, "{body}");
    body["commit"].as_str().unwrap().to_owned()
}

async fn save(core: &Core, path: &str, text: String) -> String {
    let url = format!("{}/desk/file?repo=brain&path={path}", api(core));
    write(core, path, client().put(url).body(text)).await
}

#[tokio::test]
async fn a_page_forgotten_with_its_history_leaves_its_name_in_no_commit_message() {
    let mut c = TurnCtx::new("forget_page_names").await;
    c.core.terminate();
    let repos = c.stand_in.home.join("repos");
    fs::create_dir_all(&repos).unwrap();
    for repo in ["inbox.git", "brain.git"] {
        git(
            &repos,
            &["init", "--quiet", "--bare", "--initial-branch=main", repo],
        );
    }
    let brain = repos.join("brain.git");
    let mut args = crate::server::owner_args(&c.stand_in.home);
    args.extend([
        "--forge".to_owned(),
        format!("file://{}/{{repo}}.git", repos.display()),
    ]);
    let flags: Vec<&str> = args.iter().map(String::as_str).collect();
    c.core = c.stand_in.core(&c.database, &c.magpie, &flags);

    save(&c.core, KEPT, page("Open Meadow", "Kept version one.")).await;
    let first = save(
        &c.core,
        SECRET,
        page("Quiet Harbor", "Private version one."),
    )
    .await;
    save(
        &c.core,
        SECRET,
        page("Quiet Harbor", "Private version two."),
    )
    .await;
    let back = json!({"repo": "brain", "path": SECRET, "commit": first});
    let restore = client()
        .post(format!("{}/desk/restore", api(&c.core)))
        .json(&back);
    write(&c.core, SECRET, restore).await;
    save(&c.core, KEPT, page("Open Meadow", "Kept version two.")).await;
    let before = git(&brain, &["log", "--format=%s"]);
    eprintln!("commit messages before the request:\n{before}");
    assert_eq!(before.matches("quiet-harbor").count(), 3, "{before}");

    // The core reads the Brain's pages on its own clock, and only a page it knows can be forgotten.
    wait_until("the core never read the page", async || {
        let known = "SELECT count(*) FROM memory.pages WHERE slug = 'quiet-harbor'";
        (c.scalar::<i64>(known, &[]).await == 1).then_some(())
    })
    .await;
    c.stand_in.next(&[
        tool_call(
            "forget",
            "forget",
            json!({"refs": ["page:quiet-harbor"], "scope": "page_and_history"}),
        ),
        json!({"type": "wait", "for": "tool_result"}),
        answer_frame("end", None, "Done."),
    ]);
    let said = json!({"parts": [{"type": "text", "text": "Delete page:quiet-harbor and all its history."}]});
    let talk = client()
        .post(format!("{}/alpha/talk", c.core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .json(&said)
        .send()
        .await
        .unwrap();
    assert_eq!(talk.status(), 200);
    tokio::time::timeout(WAIT, talk.text())
        .await
        .expect("the stream ended")
        .unwrap();
    let told = c.answer("forget");
    let told: Value = serde_json::from_str(told["text"].as_str().unwrap()).unwrap();
    assert_eq!(told["forgotten"], json!(["page:quiet-harbor"]), "{told}");

    // The page and its text are gone from every commit, and the other page kept both of its versions.
    let history = git(&brain, &["log", "--all", "-p", "--format="]);
    assert!(
        !history.contains("quiet-harbor") && !history.contains("Private version"),
        "{history}"
    );
    assert!(
        history.contains("Kept version one.") && history.contains("Kept version two."),
        "{history}"
    );
    let after = git(&brain, &["log", "--all", "--format=%B"]);
    eprintln!("commit messages after it:\n{after}");
    assert_eq!(after.matches(&format!("Save {KEPT}")).count(), 2, "{after}");
    assert!(
        !after.contains("quiet-harbor"),
        "a commit message names the forgotten page:\n{after}"
    );
}
