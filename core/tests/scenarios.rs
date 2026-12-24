//! `lina-core serve` answers the official scenarios its build holds (lina#851), whatever a request or its home says.

use lina_mock_magpie as magpie;
#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

use std::fs;

use lina_core::scenarios;
use magpie::Magpie;
use reqwest::Method;
use serde_json::{Value, json};
use server::{Core, TOKEN};

async fn call(core: &Core, method: Method, path: &str, body: Option<&Value>) -> (u16, String) {
    let address = format!("{}{path}", core.agents.strip_suffix("/agents").unwrap());
    let client = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let mut request = client
        .request(method, address)
        .header("x-lina-token", TOKEN);
    if let Some(body) = body {
        request = request.json(body);
    }
    let answer = request.send().await.unwrap();
    (answer.status().as_u16(), answer.text().await.unwrap())
}

async fn read(core: &Core, path: &str) -> Value {
    let (status, body) = call(core, Method::GET, path, None).await;
    assert_eq!(status, 200, "{path}: {body}");
    println!("GET {path} {status} {body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn list_and_detail_are_one_release_and_nothing_at_runtime_changes_them() {
    let database = support::database("scenarios_read_only");
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &[]);

    let list = read(&core, "/scenarios").await;
    assert_eq!(list["release"], lina_core::VERSION);
    assert_eq!(list["digest"], scenarios::catalog().digest());
    assert_eq!(list["scenarios"], json!(scenarios::catalog().scenarios()));
    let entries = list["scenarios"].as_array().unwrap();
    assert!(!entries.is_empty());
    for entry in entries {
        let path = format!("/scenarios/{}", entry["id"].as_str().unwrap());
        let detail = read(&core, &path).await;
        assert_eq!(detail["scenario"], *entry);
        assert_eq!(detail["release"], list["release"]);
        assert_eq!(detail["digest"], list["digest"]);
    }

    let id = entries[0]["id"].as_str().unwrap();
    let mut altered = entries[0].clone();
    altered["playbook"]["how"] = json!("proceed");
    altered["kits"] = json!(["code"]);
    let own = format!("/scenarios/{id}");
    for (method, path) in [
        (Method::POST, "/scenarios"),
        (Method::PUT, own.as_str()),
        (Method::PATCH, own.as_str()),
        (Method::DELETE, own.as_str()),
    ] {
        let (status, body) = call(&core, method.clone(), path, Some(&altered)).await;
        assert_eq!(status, 405, "{method} {path}: {body}");
    }
    let folder = core.home.join("toolbox/scenarios");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("planted.yaml"), altered.to_string()).unwrap();
    assert_eq!(read(&core, "/scenarios?kits=code").await, list);

    let (status, body) = call(&core, Method::GET, "/scenarios/planted", None).await;
    println!("GET /scenarios/planted {status} {body}");
    assert_eq!(status, 404);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["error"]["code"], "unknown_scenario");
}
