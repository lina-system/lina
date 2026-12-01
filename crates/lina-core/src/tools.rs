//! The tools the core runs itself.

mod file_policy;
mod read_file;

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::redact;
use read_file::ReadState;

/// The built-in tools of one turn.
pub struct Tools {
    /// The agent's working directory, the only base of a relative path.
    workdir: Option<PathBuf>,
    /// The LINA home, whose credential stores no tool reads.
    home: PathBuf,
    reads: ReadState,
}

impl Tools {
    pub fn new(workdir: Option<PathBuf>, home: PathBuf) -> Self {
        Self {
            workdir,
            home,
            reads: ReadState::default(),
        }
    }

    /// The function definitions offered on every request.
    pub fn definitions() -> Vec<Value> {
        vec![json!({
            "name": "read_file",
            "description": "Read a text file with line numbers and pagination. Output format: 'LINE_NUM|CONTENT'. Use offset and limit for large files. Reads exceeding ~100K characters are truncated on a line boundary and return a next_offset; continue with offset to read the rest. UTF-16 text is shown as UTF-8, and a Jupyter notebook (.ipynb) is shown as its cells and text outputs. PDF and office documents are not extracted, and images and other binary files cannot be read.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to read (absolute, relative, or ~/path)"},
                    "offset": {"type": "integer", "description": "Line number to start reading from (1-indexed, default: 1)", "default": 1, "minimum": 1},
                    "limit": {"type": "integer", "description": "Maximum number of lines to read (default: 2000, max: 2000). Reads are additionally capped at a ~100K-character budget with a next_offset continuation.", "default": 2000, "maximum": 2000}
                },
                "required": ["path"]
            }
        })]
    }

    /// One short line for the talk frame: for read_file the redacted path.
    pub fn preview(name: &str, arguments: &str) -> String {
        if name != "read_file" {
            return String::new();
        }
        serde_json::from_str::<Value>(arguments)
            .ok()
            .and_then(|args| {
                args["path"]
                    .as_str()
                    .map(|path| redact::file_content(path, false))
            })
            .unwrap_or_default()
    }

    /// The result object the model reads. It never fails: a refusal is an object with an "error" string.
    pub async fn run(&mut self, name: &str, arguments: &str) -> Value {
        match name {
            "read_file" => match serde_json::from_str::<Value>(arguments) {
                Ok(args) if args.is_object() => {
                    let workdir = self.workdir.as_deref();
                    self.reads.read(&args, workdir, &self.home).await
                }
                _ => json!({"error": "read_file arguments must be a JSON object"}),
            },
            _ => json!({"error": format!("Unknown tool: {name}")}),
        }
    }
}
