//! A yes to a command sent over `ssh` (lina#428): the same rule on the same machine runs without a card until the
//! conversation ends, and another machine, another rule, a call that adds a rule, or another conversation still asks.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::terminal::{answer, cards, ended};
use super::write_file::CARD;
use super::{alpha, post, results};

/// Machines no name resolves to, so a command that runs fails at once and reaches nothing.
const HOST: &str = "build.invalid";
const OTHER: &str = "other.invalid";

fn over_ssh(host: &str, remote: &str) -> String {
    format!("ssh -o BatchMode=yes -o ConnectTimeout=2 {host} '{remote}'")
}

fn bash(id: &str, command: &str) -> (String, String, serde_json::Value) {
    (id.into(), "bash".into(), json!({"command": command}))
}

#[tokio::test]
async fn a_yes_over_ssh_covers_its_rule_on_that_machine_until_the_conversation_ends() {
    let database = support::database("talk_ssh_grant");
    alpha(&database);
    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--display-name",
        "Beta",
        "--specialty",
        "Keeps the files.",
        "--persona",
        "Beta answers briefly.",
    ]);
    let first = over_ssh(HOST, "rm -rf ~/work/tmp/a");
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![bash("call_first", &first)]),
        Reply::Stream(vec!["I asked.".into()], None),
        // The turn the yes starts.
        Reply::Calls(vec![
            bash("call_again", &first),
            bash("call_same", &over_ssh(HOST, "rm -rf ~/work/tmp/b")),
            bash("call_machine", &over_ssh(OTHER, "rm -rf ~/work/tmp/a")),
            bash("call_rule", &over_ssh(HOST, "systemctl restart web")),
            bash(
                "call_both",
                &over_ssh(HOST, "rm -rf ~/work/tmp/c && systemctl restart web"),
            ),
        ]),
        Reply::Stream(vec!["Done.".into()], None),
        // Another conversation.
        Reply::Calls(vec![bash(
            "call_elsewhere",
            &over_ssh(HOST, "rm -rf ~/work/tmp/b"),
        )]),
        Reply::Stream(vec!["I asked.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Clean up on the build machine.").await;
    let asked = cards(&core).await;
    assert_eq!(asked.len(), 1, "{asked:?}");
    let approval = &asked[0]["todo"]["approval"];
    assert_eq!(approval["code"], "recursive_delete", "{approval}");
    assert_eq!(
        approval["data"],
        json!({"host": HOST, "lasts": "conversation", "codes": ["recursive_delete"]})
    );
    answer(&core, &asked[0], "approve").await;
    ended(&database, 2).await;

    let sent = magpie.requests();
    let carded = |id: &str| {
        results(&sent.last().unwrap().body)
            .into_iter()
            .find(|(call, _)| call == id)
            .unwrap_or_else(|| panic!("no result for {id}"))
            .1
            .starts_with(CARD)
    };
    assert!(!carded("call_again"));
    assert!(!carded("call_same"));
    assert!(carded("call_machine"));
    assert!(carded("call_rule"));
    assert!(carded("call_both"));

    post(&core, "beta", "Clean up on the build machine.").await;
    let waiting = cards(&core).await;
    assert_eq!(waiting.len(), 4, "{waiting:?}");
    assert!(
        waiting
            .iter()
            .any(|card| card["todo"]["approval"]["target"] == over_ssh(HOST, "rm -rf ~/work/tmp/b")),
        "{waiting:?}"
    );
}
