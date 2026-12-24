use crate::{
    api_get, api_req, db_init,
    magpie::Magpie,
    server::{self, Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN},
    store, tmp_dir,
};
use lina_core::{nodes, store::AgentId};
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test]
async fn failed_poll_commit_leaves_one_device_login_for_concurrent_polls() {
    check_delivery("device_commit", false).await;
}

#[tokio::test]
async fn failed_start_cannot_repeat_a_device_login_from_the_previous_poll() {
    check_delivery("device_start", true).await;
}

async fn check_delivery(name: &str, fail_start: bool) {
    let (table, column) = if fail_start {
        ("goals.runs", "resume_pins")
    } else {
        ("public.nodes", "seen_at")
    };
    let db = db_init(name, &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(vec![]);
    let args = server::owner_args(&tmp_dir(name));
    let core = Core::start_with_args(
        &db,
        &magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    sh! { &s, |tx| {
        nodes::machine_invite(tx,"box",&AgentId::new("alpha"),"first",Duration::from_secs(60)).await?.unwrap();
        nodes::machine_join(tx,"first","fixture").await?.unwrap();
        tx.execute("UPDATE public.nodes SET tools = '{\"codex\": {}}' WHERE name='box'", &[]).await?;
        Ok(())
    } };
    let goal = crate::open_goal(&s, "alpha", "work", None).await;
    let task = crate::plan(&s, goal, &[crate::new_task("work", &[])]).await[0];
    let run = crate::queue(&s, task, Some("lina-engine")).await.unwrap();
    let owner = |path: &str| api_req(Method::POST, &core, path, Some(TOKEN), Some(OWNER_ADDRESS));
    let ask = owner("/nodes/box/codex-device-sign-in")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["ask"]
        .clone();
    let poll = |room| {
        api_req(Method::POST,&core,"/node/poll",None,None).bearer_auth("fixture").json(&json!({
        "build":lina_core::VERSION,"room":room,"claims":[],"tools":["codex","lina-engine"],"accepts_sign_in":true,"accepts_device_sign_in":true,
        "facts":{"os":"linux","arch":"x86_64","cpus":1,"memory":1024,"slots":1,"steady":true,"fast_link":true}
    }))
    };
    let admin = crate::owner(&db).await;
    admin.batch_execute(&format!("CREATE FUNCTION fail_poll() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected poll failure'; END $$;
        CREATE CONSTRAINT TRIGGER fail_poll AFTER UPDATE OF {column} ON {table} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.{column} IS NOT NULL) EXECUTE FUNCTION fail_poll()" )).await.unwrap();
    let failed = if fail_start {
        let answer = poll(1)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(answer["sign_in"]["ask"], ask);
        assert!(answer["run"].is_null());
        let p = &answer["prepare"];
        assert_eq!(p["run"], run.0.to_string());
        api_req(Method::POST,&core,"/node/poll",None,None).bearer_auth("fixture").json(&json!({"start":{
            "run":p["run"],"claim":p["claim"],"observed":{"node":lina_core::VERSION,"engine":"test-engine","protocol":1,"kit":p["kit"],"setup":p["setup"]}
        }}))
    } else {
        poll(1)
    };
    assert_eq!(failed.send().await.unwrap().status(), 500);
    admin
        .batch_execute(&format!("DROP TRIGGER fail_poll ON {table}"))
        .await
        .unwrap();
    let running: bool = admin
        .query_one(
            "SELECT state='running' FROM goals.runs WHERE run_id=$1",
            &[&run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(running, fail_start);
    let healthy = async || {
        poll(0)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let (a, b) = tokio::join!(healthy(), healthy());
    let delivered: Vec<_> = [a, b]
        .into_iter()
        .filter_map(|v| v.get("sign_in").cloned())
        .collect();
    assert_eq!(
        delivered,
        if fail_start {
            vec![]
        } else {
            vec![json!({"ask":ask,"tool":"codex","device":true})]
        }
    );
    assert!(healthy().await.get("sign_in").is_none());
    let id = ask.as_str().unwrap();
    assert_eq!(
        owner(&format!("/nodes/box/sign-in/{id}/cancel"))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    let after = healthy().await;
    assert!(after.get("sign_in").is_none());
    assert_eq!(after["active_sign_ins"], json!([]));
    owner("/nodes/box/codex-device-sign-in")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    // Discard the reply before the client reads the login instruction.
    drop(poll(0).send().await.unwrap().error_for_status().unwrap());
    let next = healthy().await;
    assert_eq!(next["active_sign_ins"].as_array().unwrap().len(), 1);
    assert!(next.get("sign_in").is_none());
}

#[tokio::test]
async fn only_the_requesting_owner_device_can_read_a_live_prompt() {
    let db = db_init("device_prompt", &["alpha"]);
    let s = store(&db, 1).await;
    let dir = tmp_dir("device_prompt");
    let magpie = Magpie::start(vec![]);
    let mut args = server::owner_args(&dir);
    *args.iter_mut().find(|s| s.as_str() == "phone").unwrap() = "phone,stranger".into();
    let core = Core::start_with_args(
        &db,
        &magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    sh! { &s, |tx| {
        for (name, code, token) in [("box", "first", "fixture"), ("second", "other", "other-node")] {
            nodes::machine_invite(tx, name, &AgentId::new("alpha"), code, Duration::from_secs(60)).await?.unwrap();
            nodes::machine_join(tx, code, token).await?.unwrap();
        }
        tx.execute("UPDATE public.nodes SET tools = '{\"codex\": {}}' WHERE name = 'box'", &[]).await?;
        Ok(())
    } };
    let owner = |method, path: &str, addr| api_req(method, &core, path, Some(TOKEN), Some(addr));
    let node =
        |path: &str, token: &str| api_req(Method::POST, &core, path, None, None).bearer_auth(token);
    let start = "/nodes/box/codex-device-sign-in";
    assert_eq!(
        owner(Method::POST, start, "100.64.0.3")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for case in ["cancel", "expire", "legacy"] {
        let res = owner(Method::POST, start, OWNER_ADDRESS)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 202);
        let data = res.json::<Value>().await.unwrap();
        let id = data["ask"].as_str().unwrap();
        let answer = node("/node/poll", "fixture")
            .json(&json!({
                "build":lina_core::VERSION, "room":0, "tools":["codex"], "claims":[], "accepts_sign_in":true,
                "accepts_device_sign_in":case != "legacy",
                "facts":{"os":"linux","arch":"x86_64","cpus":1,"memory":1,"slots":1,"steady":true,"fast_link":true}
            }))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        let prompt = format!("/nodes/box/sign-in/{id}/prompt");
        if case == "legacy" {
            assert!(answer.get("sign_in").is_none());
        } else {
            assert_eq!(
                answer["sign_in"],
                json!({"ask":id,"tool":"codex","device":true})
            );
            let publish = |token: &str| {
                node(&format!("/node/sign-ins/{id}/prompt"), token)
                    .json(&json!({"code":"TEST-ONLY"}))
            };
            assert_eq!(publish("other-node").send().await.unwrap().status(), 409);
            assert_eq!(publish("fixture").send().await.unwrap().status(), 204);
            assert_eq!(publish("fixture").send().await.unwrap().status(), 409);
            assert_eq!(
                owner(Method::GET, &prompt, OTHER_ADDRESS)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
            let ready = owner(Method::GET, &prompt, OWNER_ADDRESS)
                .send()
                .await
                .unwrap();
            assert_eq!(ready.headers()["cache-control"], "no-store");
            assert_eq!(ready.json::<Value>().await.unwrap()["code"], "TEST-ONLY");
            assert!(
                !api_get(&core, "/nodes")
                    .await
                    .text()
                    .await
                    .unwrap()
                    .contains("TEST-ONLY")
            );
            if case == "cancel" {
                assert_eq!(
                    owner(
                        Method::POST,
                        &format!("/nodes/box/sign-in/{id}/cancel"),
                        OWNER_ADDRESS
                    )
                    .send()
                    .await
                    .unwrap()
                    .status(),
                    204
                );
            } else {
                sh! { &s, |tx| {tx.execute("UPDATE public.node_asks SET dispatched_at=now()-interval '11 minutes' WHERE ended_at IS NULL",&[]).await?;Ok(())} };
            }
        }
        assert!(
            !owner(Method::GET, &prompt, OWNER_ADDRESS)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert_eq!(
            node(&format!("/node/sign-ins/{id}/end"), "fixture")
                .json(&json!({"outcome":"codex_verified"}))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
    }
    let leaked: bool = sh! { &s, |tx| Ok(tx.query_one(
        "SELECT EXISTS(SELECT FROM public.node_asks a WHERE row_to_json(a)::text LIKE '%TEST-ONLY%')
         OR EXISTS(SELECT FROM public.events e WHERE row_to_json(e)::text LIKE '%TEST-ONLY%')", &[]
    ).await?.get(0)) };
    assert!(!leaked);
    assert!(!core.stderr().join("").contains("TEST-ONLY"));
}

#[tokio::test]
async fn device_login_needs_a_matching_completion_and_account_check() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Instant};
    let db = db_init("codex_device", &["alpha"]);
    let s = store(&db, 1).await;
    let dir = tmp_dir("codex_device");
    let magpie = Magpie::start(vec![]);
    let mut args = server::owner_args(&dir);
    args.extend(["--lease".into(), "3".into()]);
    let core = Core::start_with_args(
        &db,
        &magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    sh! { &s, |tx| {
        nodes::machine_invite(tx,"box",&AgentId::new("alpha"),"first",Duration::from_secs(60)).await?.unwrap();
        nodes::machine_join(tx,"first","fixture").await?.unwrap();
        Ok(())
    } };
    let base = core.agents.strip_suffix("/api/lina/agents").unwrap();
    fs::write(
        dir.join("state.json"),
        json!({"core":base,"token":"fixture","room":1}).to_string(),
    )
    .unwrap();
    let binary = dir.join("codex");
    fs::write(
        &binary,
        r#"#!/bin/sh
case "$*" in
 --version) echo 1; exit 0 ;;
 exec\ *) read -r title; read -r action format value redirect file; [ "$action" = printf ] && [ "$file" = proof.txt ] || exit 1; printf '%s\n' "$value" > proof.txt ;;
 'login status') echo status >> "$HOME/audit"; [ -f "$HOME/verified" ] && exit 0; echo 'Not logged in' >&2; exit 1 ;;
 app-server) echo device >> "$HOME/audit" ;;
 *) echo unexpected >> "$HOME/audit"; exit 1 ;;
esac
read -r init || exit 1
case "$init" in *'"method":"initialize"'*) ;; *) exit 1;; esac
echo '{"id":1,"result":{}}'
read -r ready && read -r start || exit 1
case "$start" in *'"method":"account/login/start"'*'"type":"chatgptDeviceCode"'*) ;; *) exit 1;; esac
if [ -f "$HOME/unsupported" ]; then echo '{"id":2,"error":{"code":-32601,"message":"TEST-ONLY"}}'; exit 0; fi
echo 'TEST-ONLY' >&2
echo '{"id":2,"result":{"type":"chatgptDeviceCode","loginId":"00000000-0000-0000-0000-000000000001","verificationUrl":"https://auth.openai.com/codex/device","userCode":"TEST-ONLY"}}'
echo '{"method":"account/login/completed","params":{"loginId":"00000000-0000-0000-0000-000000000002","success":true}}'
[ -f "$HOME/mismatch" ] && exit 0
echo '{"method":"account/login/completed","params":{"loginId":"00000000-0000-0000-0000-000000000001","success":true}}'
"#,
    ).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let mut node = tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
        .arg("run")
        .arg(&dir)
        .env_clear()
        .env("HOME", &dir)
        .env("PATH", &dir)
        .kill_on_drop(true)
        .stderr(fs::File::create(dir.join("errors")).unwrap())
        .spawn()
        .unwrap();
    let ready_by = Instant::now() + Duration::from_secs(15);
    loop {
        let devices = api_get(&core, "/nodes")
            .await
            .json::<Value>()
            .await
            .unwrap();
        let tool = &devices["nodes"][0]["tools"][0];
        if tool["name"] == "codex" && tool["state"] == "passing" {
            break;
        }
        assert!(Instant::now() < ready_by, "node did not report Codex");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for (case, want) in [
        ("unsupported", "failed"),
        ("mismatch", "failed"),
        ("signed_out", "signed_out"),
        ("verified", "verified"),
    ] {
        fs::write(dir.join(case), "").unwrap();
        let res = api_req(
            Method::POST,
            &core,
            "/nodes/box/codex-device-sign-in",
            Some(TOKEN),
            Some(OWNER_ADDRESS),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(res.status(), 202);
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let state: String = sh! { &s, |tx| Ok(tx.query_one("SELECT state FROM public.node_asks ORDER BY asked_at DESC LIMIT 1",&[]).await?.get(0)) };
            if state != "started" {
                assert_eq!(state, want);
                break;
            }
            assert!(Instant::now() < until, "{case}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        fs::remove_file(dir.join(case)).unwrap();
    }
    node.kill().await.unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("audit")).unwrap(),
        "device\ndevice\ndevice\nstatus\ndevice\nstatus\n"
    );
    assert!(
        !fs::read_to_string(dir.join("errors"))
            .unwrap()
            .contains("TEST-ONLY")
    );
    assert!(!core.stderr().join("").contains("TEST-ONLY"));
}
