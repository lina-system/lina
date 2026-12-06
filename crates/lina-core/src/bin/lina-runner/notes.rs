//! A run of a tool that takes messages while it runs (lina#1404). The tool reads its brief and each note as one JSON
//! line on stdin, and writes one JSON line for each event. It takes a note at its own next step, so a note cuts no
//! tool call.

use std::fs::File;
use std::io::{self, BufRead, BufReader, PipeReader, Write};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot};

use lina_core::redact::Exact;

use crate::folder::note;

/// Writes `words` to the tool as one user message.
async fn say(input: &mut ChildStdin, words: &str) -> io::Result<()> {
    let message = json!({"type": "user", "message": {"role": "user", "content": words}});
    input.write_all(format!("{message}\n").as_bytes()).await
}

/// Writes the brief and then each note to the tool, and closes its input at the first result, after which the tool
/// exits. A write that fails means the tool is gone.
pub async fn hand(
    mut input: ChildStdin,
    brief: String,
    mut notes: mpsc::UnboundedReceiver<String>,
    mut result: oneshot::Receiver<()>,
    log: File,
) {
    if say(&mut input, &brief).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            // First, so no note is written after a result that is already in.
            biased;
            // Also when the output ended with no result.
            _ = &mut result => break,
            Some(words) = notes.recv() => {
                if say(&mut input, &words).await.is_err() {
                    return;
                }
                note(&log, "a note reached the tool");
            }
        }
    }
    drop(input);
    while notes.recv().await.is_some() {
        note(
            &log,
            "a note came after the tool's input was closed; it was not handed",
        );
    }
}

/// The event a line of the tool's output holds, if it holds one.
fn event(line: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(line)
        .ok()
        .filter(|event| event["type"].is_string())
}

/// Copies the tool's output into log.txt through the mask, a line at a time. The text of a result goes there again as
/// plain lines, and the first result is signalled.
pub fn copy(output: PipeReader, mut log: File, mut mask: Exact, result: oneshot::Sender<()>) {
    let mut output = BufReader::new(output);
    let mut result = Some(result);
    let mut line = Vec::new();
    while output
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let _ = log.write_all(&mask.push(&line));
        if let Some(event) = event(&line).filter(|event| event["type"] == "result") {
            if let Some(text) = event["result"].as_str() {
                let _ = log.write_all(&mask.push(format!("{text}\n").as_bytes()));
            }
            if let Some(result) = result.take() {
                let _ = result.send(());
            }
        }
        line.clear();
    }
    let _ = log.write_all(&mask.end());
}

/// The lines of `text` that are no events: what the tool's last line and its usage limit are read from. An event that
/// reports on a rate limit, or quotes a file that names one, is not the tool stopping on its limit. `cut` says that
/// `text` starts inside a line, which then goes too.
pub fn plain(text: &str, cut: bool) -> String {
    text.lines()
        .skip(usize::from(cut))
        .filter(|line| event(line.as_bytes()).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}
