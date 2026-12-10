//! Result budgets: a result too large to read whole is saved under the home and the model reads a preview and the
//! path, which the engine's read tool pages through.

use std::borrow::Cow;
use std::fs;
use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

/// Maximum characters when a tool specifies no per-tool budget.
const ROUND: usize = 200_000;
const PREVIEW: usize = 1_500;

/// Shortens `text` when it exceeds `budget` (or [`ROUND`] when unbudgeted).
pub fn fit(home: &Path, budget: Option<usize>, text: String) -> String {
    if text.chars().count() > budget.unwrap_or(ROUND) {
        shorten(home, &text)
    } else {
        text
    }
}

/// Saves the whole text to a fresh file under the home and returns the block the model reads instead.
fn shorten(home: &Path, text: &str) -> String {
    let dir = home.join("tool-results");
    // The name is fresh: the call id comes from the model and never enters a path.
    let path = dir.join(format!("{}.txt", Uuid::new_v4().simple()));
    let pageable = pageable(text);
    let saved = fs::create_dir_all(&dir).and_then(|()| fs::write(&path, &*pageable));
    let chars = text.chars().count();
    let place = match saved {
        Ok(()) => format!(
            "Full output saved to: {}\nRead that file to see specific sections of this output.",
            path.display()
        ),
        Err(_) => "The full output could not be saved.".to_owned(),
    };
    let (preview, more) = preview(&pageable);
    format!(
        "<persisted-output>\nThis tool result was too large ({chars} characters).\n{place}\n\nPreview (first {} chars):\n{preview}{}\n</persisted-output>",
        preview.chars().count(),
        if more { "\n..." } else { "" }
    )
}

/// The text in lines a reader can page: a result's strings keep their own newlines, where its JSON text has them
/// escaped on one line that the engine's `read` would cut.
fn pageable(text: &str) -> Cow<'_, str> {
    match serde_json::from_str(text) {
        Ok(Value::String(string)) => string.into(),
        Ok(Value::Object(members)) => {
            let mut lines = String::new();
            for (key, value) in members {
                lines.push_str(&match value {
                    Value::String(string) => format!("{key}:\n{string}\n"),
                    other => format!("{key}: {other:#}\n"),
                });
            }
            lines.into()
        }
        _ => text.into(),
    }
}

/// The first characters of the text, cut after the last newline when that newline is past the half, and whether
/// any text was cut.
fn preview(text: &str) -> (&str, bool) {
    let Some((end, _)) = text.char_indices().nth(PREVIEW) else {
        return (text, false);
    };
    let head = &text[..end];
    let cut = head
        .rfind('\n')
        .filter(|newline| head[..*newline].chars().count() > PREVIEW / 2)
        .map_or(end, |newline| newline + 1);
    (&text[..cut], true)
}
