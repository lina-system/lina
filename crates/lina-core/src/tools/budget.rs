//! Result budgets: a result too large to read whole is saved under the home and the model reads a preview and the
//! path, which read_file pages through.

use std::borrow::Cow;
use std::fs;
use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

/// The characters the results of one round may take together.
const ROUND: usize = 200_000;
const PREVIEW: usize = 1_500;

/// Each result shortened when it is over its own budget, then the largest left whole until the round fits.
pub fn fit(home: &Path, results: Vec<(Option<usize>, String)>) -> Vec<String> {
    let mut shortened = Vec::with_capacity(results.len());
    let mut texts: Vec<String> = results
        .into_iter()
        .map(|(budget, text)| {
            let over = budget.is_some_and(|budget| text.chars().count() > budget);
            shortened.push(over);
            if over { shorten(home, &text) } else { text }
        })
        .collect();
    let mut sizes: Vec<usize> = texts.iter().map(|text| text.chars().count()).collect();
    while sizes.iter().sum::<usize>() > ROUND {
        // Reversed, so of equal sizes the first in reply order goes.
        let Some(index) = (0..texts.len())
            .rev()
            .filter(|index| !shortened[*index])
            .max_by_key(|index| sizes[*index])
        else {
            break;
        };
        texts[index] = shorten(home, &texts[index]);
        sizes[index] = texts[index].chars().count();
        shortened[index] = true;
    }
    texts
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
            "Full output saved to: {}\nUse the read_file tool with offset and limit to access specific sections of this output.",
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

/// The text in lines read_file can page: a result's strings keep their own newlines, where its JSON text has them
/// escaped on one line that read_file would cut.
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
