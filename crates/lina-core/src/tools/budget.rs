//! Result bound and budgets: saves an oversized result under home and returns a preview + path.

use std::borrow::Cow;
use std::fs;
use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

const PREVIEW: usize = 1_500;

/// The most UTF-8 bytes one tool result may take when it reaches the model, from the core or its engine. The gateway
/// route swaps a larger result for a file on its own machine somewhere between 50,000 and 56,000 characters, so the
/// model could not read it from here. Bytes are never fewer than characters, so a byte bound holds however the route
/// counts, and 32,000 stays well under its token limit. The engine takes the same number in `open` (docs/core/engine.md).
pub const RESULT_MAX: usize = 32_000;

/// Shortens `text` when it exceeds [`RESULT_MAX`] bytes or its tool's own `budget` in characters.
pub fn fit(home: &Path, budget: Option<usize>, text: String) -> String {
    if text.len() > RESULT_MAX || budget.is_some_and(|b| text.chars().count() > b) {
        shorten(home, &text)
    } else {
        text
    }
}

fn shorten(home: &Path, text: &str) -> String {
    let dir = home.join("tool-results");
    // Fresh UUID prevents any model-supplied call id from entering a filesystem path.
    let path = dir.join(format!("{}.txt", Uuid::new_v4().simple()));
    let pageable = pageable(text);
    let place = if fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&path, &*pageable))
        .is_ok()
    {
        format!(
            "Full output saved to: {}\nRead that file to see specific sections of this output.",
            path.display()
        )
    } else {
        "The full output could not be saved.".to_owned()
    };
    let (preview, more) = preview(&pageable);
    let (total, head) = (text.chars().count(), preview.chars().count());
    let ellipsis = if more { "\n..." } else { "" };
    format!(
        "<persisted-output>\nThis tool result was too large ({total} characters).\n{place}\n\nPreview (first {head} chars):\n{preview}{ellipsis}\n</persisted-output>"
    )
}

fn pageable(text: &str) -> Cow<'_, str> {
    let kv = |(k, v): (String, Value)| match v {
        Value::String(s) => format!("{k}:\n{s}\n"),
        other => format!("{k}: {other:#}\n"),
    };
    match serde_json::from_str(text) {
        Ok(Value::String(s)) => s.into(),
        Ok(Value::Object(map)) => map.into_iter().map(kv).collect::<String>().into(),
        _ => text.into(),
    }
}

fn preview(text: &str) -> (&str, bool) {
    let Some((end, _)) = text.char_indices().nth(PREVIEW) else {
        return (text, false);
    };
    let head = &text[..end];
    let ok = |nl: &usize| head[..*nl].chars().count() > PREVIEW / 2;
    let cut = head.rfind('\n').filter(ok).map_or(end, |nl| nl + 1);
    (&text[..cut], true)
}
