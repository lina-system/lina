use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Output;
use std::thread;

use serde_json::json;

use crate::{cli_err, cli_ok, lina_cli, support};

fn gateway() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let body = json!({"object": "list", "data": [{"id": "picky", "reasoning_levels": ["low", "high", "xhigh"]}, {"id": "plain", "reasoning_levels": []}]}).to_string();
    thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, mut line) = (s.unwrap(), String::new());
            let mut r = BufReader::new(&s);
            while r.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    base
}
fn run(db: &support::Database, base: &str, args: &[&str]) -> Output {
    lina_cli(
        &[
            ("LINA_STORE_OWNER_DSN", &db.owner_dsn()),
            ("MAGPIE_API_KEY", "a-key"),
            ("MAGPIE_BASE_URL", base),
        ],
        args,
    )
}
fn set(db: &support::Database, base: &str, id: &str, m: Option<&str>, e: Option<&str>) -> Output {
    let mut args = vec!["agent", "set", id];
    if let Some(m) = m {
        args.extend(["--model", m]);
    }
    if let Some(e) = e {
        args.extend(["--reasoning-effort", e]);
    }
    run(db, base, &args)
}
fn closed() -> String {
    format!(
        "http://{}/v1",
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    )
}

#[test]
fn agent_set_refuses_an_effort_the_model_does_not_take_and_names_the_levels() {
    let (db, base) = (support::database("agent_effort_refused"), gateway());
    eq! { cli_err(&set(&db, &base, "a", Some("picky"), None)), "lina-core: the model picky does not take the reasoning effort medium; it takes low, high, xhigh\n" };
    cli_ok(&set(&db, &base, "a", Some("picky"), Some("high")));
    ok! { cli_err(&set(&db, &base, "a", None, Some("max"))).contains("it takes low, high, xhigh") };
    eq! { cli_ok(&run(&db, &base, &["agent", "list"])), "a\tpicky\thigh\n" };
}

#[test]
fn agent_set_takes_any_effort_when_the_gateway_names_no_levels_or_cannot_be_read() {
    let (db, base) = (support::database("agent_effort_taken"), gateway());
    cli_ok(&set(&db, &base, "a", Some("plain"), Some("max")));
    cli_ok(&set(&db, &closed(), "c", Some("picky"), None));
    eq! { cli_ok(&run(&db, &base, &["agent", "list"])), "a\tplain\tmax\nc\tpicky\tmedium\tnot taken by its model, which takes low, high, xhigh\n" };
}

#[test]
fn agent_set_refuses_a_model_the_gateway_does_not_list_and_list_marks_one_already_stored() {
    let (db, base) = (support::database("agent_model_unlisted"), gateway());
    eq! { cli_err(&set(&db, &base, "a", Some("unlisted"), None)), "lina-core: the gateway does not list the model unlisted\n" };
    eq! { cli_ok(&run(&db, &base, &["agent", "list"])), "" };
    cli_ok(&set(&db, &base, "a", Some("plain"), None));
    cli_ok(&set(&db, &closed(), "b", Some("unlisted"), None));
    eq! { cli_err(&set(&db, &base, "b", None, Some("high"))), "lina-core: the gateway does not list the model unlisted\n" };
    eq! { cli_ok(&run(&db, &base, &["agent", "list"])), "a\tplain\tmedium\nb\tunlisted\tmedium\tnot listed by the gateway\n" };
}
