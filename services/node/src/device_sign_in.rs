use super::{Core, sign_in::command};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

pub(super) async fn login(core: &Core, id: Uuid, binary: &Path) -> Option<()> {
    let mut child = command(binary)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut input = child.stdin.take()?;
    let mut output = BufReader::new(child.stdout.take()?.take(1024 * 1024)).lines();
    let init = json!({"method":"initialize","id":1,"params":{"clientInfo":{"name":"lina_node","title":"LINA","version":env!("CARGO_PKG_VERSION")}}});
    input.write_all(format!("{init}\n").as_bytes()).await.ok()?;
    let mut initialized = false;
    let mut login = None;
    while let Some(line) = output.next_line().await.ok()? {
        let msg: Value = serde_json::from_str(&line).ok()?;
        if msg["id"] == 1 && !initialized {
            msg["result"].as_object()?;
            initialized = true;
            let start = json!({"id":2,"method":"account/login/start","params":{"type":"chatgptDeviceCode"}});
            input
                .write_all(format!("{{\"method\":\"initialized\"}}\n{start}\n").as_bytes())
                .await
                .ok()?;
        } else if msg["id"] == 2 && initialized && login.is_none() {
            let result = &msg["result"];
            if result["type"] != "chatgptDeviceCode"
                || result["verificationUrl"] != "https://auth.openai.com/codex/device"
            {
                return None;
            }
            login = Some(
                result["loginId"]
                    .as_str()
                    .filter(|s| !s.is_empty())?
                    .to_owned(),
            );
            core.device_prompt(id, result["userCode"].as_str()?)
                .await
                .ok()?;
        } else if msg["method"] == "account/login/completed"
            && let Some(expected) = &login
        {
            let params = &msg["params"];
            if params["loginId"].as_str() == Some(expected.as_str()) {
                return (params["success"] == true).then_some(());
            }
        }
    }
    None
}
