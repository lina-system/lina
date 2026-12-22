use super::*;

fn result(c: &TurnCtx, name: &str) -> Value {
    let reply = c.answer(name);
    serde_json::from_str(reply["text"].as_str().unwrap()).unwrap()
}

async fn call(c: &TurnCtx, name: &str, args: Value) -> Value {
    c.stand_in.next(&[
        tool_call(name, "agent_skill", args),
        json!({"type": "wait", "for": "tool_result"}),
        answer_frame(&format!("end-{name}"), None, "Done."),
    ]);
    c.post("Maintain my skill.").await;
    result(c, name)
}

#[tokio::test]
async fn agent_skill_tool_runs_checked_versioned_lifecycle_and_rollback() {
    let c = TurnCtx::new("agent_skill_tool").await;

    let v1_md = "---\nname: my-method\ndescription: Checks invoices.\n---\nStep 1.\n";
    let v2_md = "---\nname: my-method\ndescription: Checks invoices.\n---\nStep 1.\nStep 2.\n";

    let created = call(
        &c,
        "create",
        json!({
            "action": "create",
            "name": "my-method",
            "note": "Initial version",
            "files": [{"path": "SKILL.md", "content": v1_md}],
        }),
    )
    .await;
    let skill_id = created["skill"]["skill_id"].as_str().unwrap().to_owned();
    assert_eq!(created["skill"]["version"], 1);

    let secret_refused = call(
        &c,
        "create_secret",
        json!({
            "action": "create",
            "name": "bad-secret",
            "files": [{"path": "SKILL.md", "content": "---\nname: bad-secret\n---\nOPENAI_API_KEY=sk-1234567890abcdefghijklmnop\n"}],
        }),
    )
    .await;
    assert!(
        secret_refused["error"].is_string(),
        "expected secret refusal: {secret_refused}"
    );

    let listed = call(&c, "list", json!({"action": "list"})).await;
    assert_eq!(listed["skills"].as_array().unwrap().len(), 1);
    assert_eq!(listed["skills"][0]["name"], "my-method");

    let draft = call(
        &c,
        "draft",
        json!({
            "action": "draft",
            "skill_id": skill_id,
            "base_version": 1,
            "summary": "Add step 2",
            "files": [{"path": "SKILL.md", "content": v2_md}],
        }),
    )
    .await;
    let rev_id = draft["revision_id"].as_str().unwrap().to_owned();
    assert_eq!(draft["status"], "draft");
    assert_eq!(draft["diff_summary"]["modified_files"], json!(["SKILL.md"]));

    let unchecked_promote = call(
        &c,
        "promote_unchecked",
        json!({"action": "promote", "revision_id": rev_id}),
    )
    .await;
    assert!(
        unchecked_promote["error"].is_string(),
        "expected unchecked promote refusal: {unchecked_promote}"
    );

    let checked = call(
        &c,
        "check",
        json!({"action": "check", "revision_id": rev_id}),
    )
    .await;
    assert_eq!(checked["check_status"], "passed", "{checked}");
    assert_eq!(checked["evidence"]["passed"], true);

    let promoted = call(
        &c,
        "promote",
        json!({"action": "promote", "revision_id": rev_id}),
    )
    .await;
    assert_eq!(promoted["skill"]["version"], 2, "{promoted}");

    let got_v2 = call(&c, "get_v2", json!({"action": "get", "name": "my-method"})).await;
    assert_eq!(got_v2["active_version"], 2);
    assert_eq!(got_v2["skill"]["files"][0]["content"], v2_md);

    let rolled = call(
        &c,
        "rollback",
        json!({
            "action": "rollback",
            "skill_id": skill_id,
            "target_version": 1,
            "reason": "Step 2 regressed checks",
        }),
    )
    .await;
    assert_eq!(rolled["from_version"], 2);
    assert_eq!(rolled["to_version"], 1);

    let got_v1 = call(&c, "get_v1", json!({"action": "get", "skill_id": skill_id})).await;
    assert_eq!(got_v1["active_version"], 1);
    assert_eq!(got_v1["skill"]["files"][0]["content"], v1_md);

    let draft_reject = call(
        &c,
        "draft_reject",
        json!({
            "action": "draft",
            "skill_id": skill_id,
            "base_version": 1,
            "summary": "Unwanted change",
            "files": [{"path": "SKILL.md", "content": v2_md}],
        }),
    )
    .await;
    let reject_id = draft_reject["revision_id"].as_str().unwrap();
    let rejected = call(
        &c,
        "reject",
        json!({"action": "reject", "revision_id": reject_id}),
    )
    .await;
    assert_eq!(rejected["status"], "rejected");
}
