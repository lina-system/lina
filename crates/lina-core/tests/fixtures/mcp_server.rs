//! A stdio MCP server for tests/talk/mcp.rs: newline-delimited JSON-RPC on stdin and stdout. Its first argument names a file
//! that gets its own pid as the first line, then one `call <tool>` line for each tools/call it receives, so a test sees
//! that it ran, how often it was called, and that it is gone. It ends when stdin does, as an MCP server ends with its
//! client. Tools: echo, env (the value of an environment variable), crash (exits mid-call), hang (never answers) and
//! shot (a text block and a 1x1 PNG image block; the text is `chars` times "x" when that argument is given).

use std::fs::OpenOptions;
use std::io::{BufRead, Write, stdin, stdout};
use std::process::exit;

use serde_json::{Value, json};

/// The base64 of a 1x1 PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn main() {
    let log = std::env::args()
        .nth(1)
        .expect("the log file is the first argument");
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    writeln!(log, "{}", std::process::id()).unwrap();
    // The line a core forwards to its own stderr, with the secret a test put in the environment, if any.
    eprintln!(
        "ready {}",
        std::env::var("LINA_FIXTURE_SECRET").unwrap_or_default()
    );
    for line in stdin().lock().lines() {
        let Ok(request) = serde_json::from_str::<Value>(&line.unwrap()) else {
            continue;
        };
        // A notification has no id and no answer.
        let Some(id) = request.get("id") else {
            continue;
        };
        let params = &request["params"];
        let result = match request["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mcp-fixture", "version": "0"},
            }),
            "tools/list" => json!({"tools": tools()}),
            "tools/call" => {
                let tool = params["name"].as_str().unwrap_or_default();
                writeln!(log, "call {tool}").unwrap();
                match tool {
                    "echo" => text(format!(
                        "echo: {}",
                        params["arguments"]["text"].as_str().unwrap_or_default()
                    )),
                    "env" => text(
                        std::env::var(params["arguments"]["name"].as_str().unwrap_or_default())
                            .unwrap_or_default(),
                    ),
                    "shot" => {
                        let text = params["arguments"]["chars"].as_u64().map_or_else(
                            || "a screenshot".to_owned(),
                            |chars| "x".repeat(chars as usize),
                        );
                        json!({"content": [
                            {"type": "text", "text": text},
                            {"type": "image", "data": PNG, "mimeType": "image/png"},
                        ]})
                    }
                    "crash" => exit(1),
                    // Never answers; the loop goes on reading, so the end of stdin still ends the process.
                    "hang" => continue,
                    _ => {
                        json!({"isError": true, "content": [{"type": "text", "text": "no such tool"}]})
                    }
                }
            }
            method => {
                let error = json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("no method {method}")}});
                reply(&error);
                continue;
            }
        };
        reply(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
}

fn reply(message: &Value) {
    let mut out = stdout().lock();
    writeln!(out, "{message}").unwrap();
    out.flush().unwrap();
}

fn text(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

fn tools() -> Value {
    let schema = |properties: Value| json!({"type": "object", "properties": properties});
    json!([
        {"name": "echo", "description": "Says the text back.",
            "inputSchema": schema(json!({"text": {"type": "string"}}))},
        {"name": "env", "description": "The value of an environment variable of this server.",
            "inputSchema": schema(json!({"name": {"type": "string"}}))},
        {"name": "crash", "description": "Ends this server mid-call.", "inputSchema": schema(json!({}))},
        {"name": "hang", "description": "Never answers.", "inputSchema": schema(json!({}))},
        {"name": "shot", "description": "A screenshot: a text and a PNG.",
            "inputSchema": schema(json!({"chars": {"type": "number"}}))},
    ])
}
