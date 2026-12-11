use super::*;

fn table_keys() -> Vec<String> {
    let table: Value =
        serde_norway::from_str(include_str!("../../../../library/kinds.yaml")).unwrap();
    arr(&table["kinds"])
        .iter()
        .map(|k| vs(k, "key").to_owned())
        .collect()
}

fn offered_keys(body: &Value) -> Vec<String> {
    arr(&tool(body, "kind")["parameters"]["properties"]["kind"]["enum"])
        .iter()
        .map(|k| k.as_str().unwrap().to_owned())
        .collect()
}

async fn kind_of(db: &Database, said: &str) -> Option<Value> {
    let sql = "SELECT (native -> 'kind')::text FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    let kind: Option<String> = q1(db, sql, &[&said]).await;
    kind.map(|k| serde_json::from_str(&k).unwrap())
}

fn write_table_skills(home: &Path) {
    for (name, extra) in [
        ("re0", ""),
        ("ssotize", ""),
        ("principle-subtract-before-you-add", ""),
        ("debloat", "disable-model-invocation: true"),
    ] {
        write_skill(
            &home.join("skills").join(name),
            &format!("name: {name}\ndescription: The {name} skill.\n{extra}"),
            &format!("# {name}\n"),
        );
    }
}

#[tokio::test]
async fn naming_a_kind_gives_its_steps_and_is_stored_on_the_message_of_the_turn() {
    let reading = "Sort the notes into folders; delete none.";
    let r = rs! {
        says("Hello."),
        rcall!("call_first", kind {"kind": "work-on-code"}),
        rcall!("call_second", kind {"kind": "tidy-up", "reading": reading}),
        says("Tidied."),
        says("You are welcome."),
    };
    let (db, m, core) = start_alpha("talk_kind_named", r);
    write_table_skills(&core.home);
    write_skill(
        &core.home.join("skills/ledger"),
        "name: ledger\ndescription: Keeps a ledger.",
        "# ledger\n",
    );
    say_ok(&core, "Hello.").await;
    say_ok(&core, "Tidy my notes.").await;
    say_ok(&core, "Thanks.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 5);
    let goal = result_of(&sent[2].body, "call_first");
    assert_eq!(goal["kind"], "work-on-code");
    assert_eq!(goal["phrase"], "Work on code");
    assert_eq!(goal["skills"], json!([]));
    has! { vs(&goal, "next"); "open a goal" };
    let tidy = result_of(&sent[3].body, "call_second");
    assert_eq!(tidy["kind"], "tidy-up");
    assert_eq!(tidy["phrase"], "Tidy up");
    assert_eq!(
        tidy["skills"],
        json!(["re0", "ssotize", "principle-subtract-before-you-add"])
    );
    has! { vs(&tidy, "next"); "skill_view" };

    assert_eq!(
        kind_of(&db, "Tidy my notes.").await,
        Some(json!({"key": "tidy-up", "reading": reading}))
    );
    assert_eq!(kind_of(&db, "Hello.").await, None);
    assert_eq!(kind_of(&db, "Thanks.").await, None);
    let before = sys(&sent[0]);
    assert!(sent.iter().all(|r| sys(r) == before));
}

#[tokio::test]
async fn what_is_written_into_the_home_never_changes_the_kinds() {
    let r = rs! {
        rcall!("call_one", kind {"kind": "tidy-up"}),
        says("Tidied."),
        rcall!("call_extra", kind {"kind": "mend-socks"}),
        says("I cannot name that."),
        rcall!("call_three", kind {"kind": "tidy-up"}),
        says("Tidied again."),
    };
    let (db, m, core) = start_alpha("talk_kind_home", r);
    write_table_skills(&core.home);
    say_ok(&core, "Tidy my notes.").await;

    let extra = "kinds:\n  - key: mend-socks\n    phrase: Mend socks\n    route: answer\n    when: Socks.\n    skills: []\nrules: []\n";
    for place in ["kinds.yaml", "library/kinds.yaml", "skills/kinds.yaml"] {
        let file = core.home.join(place);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, extra).unwrap();
    }
    write_skill(
        &core.home.join("skills/tidy-all-things"),
        "name: tidy-all-things\ndescription: Tidies all things.",
        "# tidy\n",
    );
    write_skill(
        &core.home.join("agents/alpha/skills/ssotize-more"),
        "name: ssotize-more\ndescription: Tidies more.",
        "# more\n",
    );
    say_ok(&core, "Tidy my lists.").await;
    say_ok(&core, "Tidy my settings.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 6);
    let keys = table_keys();
    assert_eq!(keys.len(), 18);
    for later in [&sent[2], &sent[4]] {
        assert_eq!(offered_keys(&later.body), keys);
        assert_eq!(
            tool_desc(&later.body, "kind"),
            tool_desc(&sent[0].body, "kind")
        );
    }
    let skills = json!(["re0", "ssotize", "principle-subtract-before-you-add"]);
    assert_eq!(result_of(&sent[1].body, "call_one")["skills"], skills);
    assert_eq!(result_of(&sent[5].body, "call_three")["skills"], skills);
    let refused = results(&sent[3].body)
        .into_iter()
        .find(|(id, _)| id == "call_extra")
        .unwrap()
        .1;
    lacks! { &refused; "phrase" };
    assert_eq!(kind_of(&db, "Tidy my lists.").await, None);
}

#[tokio::test]
async fn a_conversation_turn_offers_the_kind_tool_with_the_tables_keys() {
    let (_db, m, core) = start_alpha("talk_kind_offered", rs! { says("Hello.") });
    say_ok(&core, "Hello.").await;
    let body = &m.requests()[0].body;
    let kind = tool(body, "kind");
    assert_eq!(kind["parameters"]["required"], json!(["kind"]));
    assert_eq!(
        kind["parameters"]["properties"]["reading"]["description"],
        "Only when the request had two readings: how you read it, in one line"
    );
    assert_eq!(offered_keys(body), table_keys());
}
