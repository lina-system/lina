//! write_file: the whole content of a file, written through the write policy. A protected instruction file asks the
//! person first; the checkpoint of the turn is taken before the first write.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::checkpoint::Checkpoint;
use super::{Entry, Needs, Sharing, Step, Tools, file_policy, write_policy};
use crate::ask::Question;
use crate::redact;

/// write_file in the table. It writes, so it runs alone against any call that touches its path.
pub fn register(tools: &mut Tools, needs: &Needs, checkpoint: Arc<Checkpoint>) {
    tools.register(
        "write_file",
        entry(
            needs.workdir.clone(),
            needs.services.home.clone(),
            checkpoint,
        ),
    );
}

fn entry(workdir: Option<PathBuf>, home: PathBuf, checkpoint: Arc<Checkpoint>) -> Entry {
    let (scope, asked_in) = (workdir.clone(), workdir.clone());
    Entry {
        description: "Write content to a file, completely replacing existing content. Use this instead of echo/cat heredoc in terminal. Creates parent directories automatically. OVERWRITES the entire file — use 'patch' for targeted edits. Writing an instruction file such as AGENTS.md asks the person first. The result's bytes_written is the size of the new file; do NOT re-read the file to check the write landed.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to write (will be created if it doesn't exist, overwritten if it does)"},
                "content": {"type": "string", "description": "Complete content to write to the file"}
            },
            "required": ["path", "content"]
        }),
        step: Step::WritingAFile,
        preview: Box::new(|args| {
            args["path"]
                .as_str()
                .map(|path| redact::file_content(path, false))
                .unwrap_or_default()
        }),
        sharing: Box::new(move |args| Sharing {
            paths: args["path"]
                .as_str()
                .and_then(|raw| file_policy::resolve(raw, scope.as_deref()))
                .map(|path| fs::canonicalize(&path).unwrap_or(path))
                .into_iter()
                .collect(),
            writes: true,
        }),
        budget: Some(100_000),
        ask: Box::new(move |args| {
            let raw = args["path"].as_str()?;
            if !write_policy::asks(raw, asked_in.as_deref()) {
                return None;
            }
            let target = redact::file_content(raw, false);
            let bytes = args["content"].as_str().map_or(0, str::len);
            let verb = match file_policy::resolve(raw, asked_in.as_deref()) {
                Some(path) if path.exists() => "overwrite",
                _ => "create",
            };
            Some(Question::Approval {
                summary: format!("write_file: {verb} {target} ({bytes} bytes)"),
                target,
                code: None,
                data: None,
            })
        }),
        body: Box::new(move |args, _, _, _| {
            let (workdir, home, checkpoint) = (workdir.clone(), home.clone(), checkpoint.clone());
            Box::pin(async move { write(&args, workdir, home, &checkpoint).await })
        }),
    }
}

async fn write(
    args: &Value,
    workdir: Option<PathBuf>,
    home: PathBuf,
    checkpoint: &Checkpoint,
) -> Value {
    let Some(raw) = args["path"].as_str().filter(|path| !path.is_empty()) else {
        return json!({"error": "write_file: missing required field 'path'. Re-emit the tool call with both 'path' and 'content' set."});
    };
    let Some(content) = args["content"].as_str() else {
        return json!({"error": "write_file: 'content' must be a string. Re-emit the tool call with the full content."});
    };
    let target = match write_policy::authorize(raw, workdir.as_deref(), &home) {
        Ok(target) => target,
        Err(refusal) => return refusal,
    };
    checkpoint.before_write().await;
    let content = content.to_owned();
    let written = tokio::task::spawn_blocking(move || {
        write_policy::commit(&target, &content).map(|()| (target, content.len()))
    })
    .await;
    match written {
        Ok(Ok((target, bytes))) => {
            let path = target.resolved.display().to_string();
            json!({"bytes_written": bytes, "resolved_path": path, "files_modified": [path]})
        }
        Ok(Err(refusal)) => refusal,
        Err(_) => json!({"error": "The write did not finish."}),
    }
}
