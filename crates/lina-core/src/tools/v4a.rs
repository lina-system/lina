//! The V4A patch format (`*** Begin Patch` ... `*** End Patch`): parse a patch into operations and apply an
//! update's hunks to text in memory. It never touches the filesystem; the patch tool checks the real paths.

use std::sync::LazyLock;

use regex::Regex;

use super::fuzzy::find_and_replace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    Add {
        path: String,
        content: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
    Delete {
        path: String,
    },
}

impl Operation {
    /// Every path the operation touches, a move's target included.
    pub fn paths(&self) -> Vec<&str> {
        match self {
            Operation::Add { path, .. } | Operation::Delete { path } => vec![path],
            Operation::Update { path, move_to, .. } => std::iter::once(path.as_str())
                .chain(move_to.as_deref())
                .collect(),
        }
    }
}

/// One change block: the lines to find (context and removed) and what replaces them (context and added).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hunk {
    /// The text between the `@@` markers; it says where in the file the hunk belongs.
    pub context_hint: Option<String>,
    pub lines: Vec<HunkLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkLine {
    /// `' '` context, `'-'` removed, `'+'` added.
    pub prefix: char,
    pub content: String,
}

// Markers match whole lines at column 0, so a content line that only mentions one ("+*** End Patch")
// cannot cut the patch short.
static BEGIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Begin\s+Patch\s*$").unwrap());
static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*\*\*\s*End\s+Patch\s*$").unwrap());
static UPDATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Update\s+File:\s*(.+)").unwrap());
static ADD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Add\s+File:\s*(.+)").unwrap());
static DELETE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Delete\s+File:\s*(.+)").unwrap());
static MOVE_TO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Move\s+to:\s*(.+)").unwrap());
static MOVE_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\*\*\*\s*Move\s+File:\s*(.+)").unwrap());
static HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^@@\s*(.+?)\s*@@").unwrap());

enum Kind {
    Add,
    Update,
}

/// The operation being read: its hunks so far, and the hunk lines are still joining.
struct Draft {
    kind: Kind,
    path: String,
    move_to: Option<String>,
    hunks: Vec<Hunk>,
    hunk: Option<Hunk>,
}

impl Draft {
    fn new(kind: Kind, path: &str) -> Self {
        // An Add collects every '+' line into one hunk; an Update opens its hunk at '@@' or its first line.
        let hunk = matches!(kind, Kind::Add).then(Hunk::default);
        Draft {
            kind,
            path: path.trim().to_string(),
            move_to: None,
            hunks: Vec::new(),
            hunk,
        }
    }

    fn flush_hunk(&mut self) {
        if let Some(hunk) = self.hunk.take().filter(|hunk| !hunk.lines.is_empty()) {
            self.hunks.push(hunk);
        }
    }

    fn add_line(&mut self, line: &str) {
        let hunk = self.hunk.get_or_insert_with(Hunk::default);
        match line.chars().next() {
            Some(prefix @ ('+' | '-' | ' ')) => hunk.lines.push(HunkLine {
                prefix,
                content: line[1..].to_string(),
            }),
            // "\ No newline at end of file" says nothing about content.
            Some('\\') => {}
            // A line the model forgot to prefix reads as context.
            _ => hunk.lines.push(HunkLine {
                prefix: ' ',
                content: line.to_string(),
            }),
        }
    }

    fn finish(mut self) -> Result<Operation, String> {
        self.flush_hunk();
        if self.path.is_empty() {
            return Err("Operation with empty file path".into());
        }
        match self.kind {
            Kind::Add => {
                let mut content: String = self
                    .hunks
                    .iter()
                    .flat_map(|hunk| &hunk.lines)
                    .filter(|line| line.prefix == '+')
                    .map(|line| line.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !content.is_empty() {
                    content.push('\n');
                }
                Ok(Operation::Add {
                    path: self.path,
                    content,
                })
            }
            Kind::Update if self.hunks.is_empty() && self.move_to.is_none() => {
                Err(format!("UPDATE {:?}: no hunks found", self.path))
            }
            Kind::Update => Ok(Operation::Update {
                path: self.path,
                move_to: self.move_to,
                hunks: self.hunks,
            }),
        }
    }
}

/// The operations of a patch; an empty patch has none. A patch without `*** Begin Patch` is read from the top.
pub fn parse(patch: &str) -> Result<Vec<Operation>, String> {
    // A stray '\r' would land in every line's content and defeat the markers.
    let lines: Vec<&str> = patch
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut start = None;
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate() {
        if BEGIN.is_match(line) {
            start = Some(index);
        } else if END.is_match(line) {
            end = index;
            break;
        }
    }
    let body = &lines[start.map_or(0, |index| index + 1)..end];

    let mut parsed = Parsed::default();
    let mut current: Option<Draft> = None;
    for line in body {
        if let Some(path) = capture(&UPDATE, line) {
            parsed.close(current.replace(Draft::new(Kind::Update, path)));
        } else if let Some(path) = capture(&ADD, line) {
            parsed.close(current.replace(Draft::new(Kind::Add, path)));
        } else if let Some(path) = capture(&DELETE, line) {
            parsed.close(current.take());
            parsed.whole(path.trim(), None);
        } else if let Some(pair) = capture(&MOVE_FILE, line) {
            parsed.close(current.take());
            match pair.split_once("->") {
                Some((from, to)) if !to.trim().is_empty() => {
                    parsed.whole(from.trim(), Some(to.trim()))
                }
                _ => parsed.errors.push(format!(
                    "MOVE {:?}: missing destination path (expected 'src -> dst')",
                    pair.trim()
                )),
            }
        } else if let (
            Some(target),
            Some(Draft {
                kind: Kind::Update,
                move_to,
                ..
            }),
        ) = (capture(&MOVE_TO, line), current.as_mut())
        {
            *move_to = Some(target.trim().to_string());
        } else if line.starts_with("@@") {
            if let Some(draft) = current.as_mut() {
                draft.flush_hunk();
                let context_hint = HINT.captures(line).map(|found| found[1].to_string());
                draft.hunk = Some(Hunk {
                    context_hint,
                    lines: Vec::new(),
                });
            }
        } else if let (Some(draft), false) = (current.as_mut(), line.is_empty()) {
            draft.add_line(line);
        }
    }
    parsed.close(current.take());
    if parsed.errors.is_empty() {
        Ok(parsed.operations)
    } else {
        Err(format!("Parse error: {}", parsed.errors.join("; ")))
    }
}

#[derive(Default)]
struct Parsed {
    operations: Vec<Operation>,
    errors: Vec<String>,
}

impl Parsed {
    fn close(&mut self, draft: Option<Draft>) {
        match draft.map(Draft::finish) {
            Some(Ok(operation)) => self.operations.push(operation),
            Some(Err(error)) => self.errors.push(error),
            None => {}
        }
    }

    /// A Delete or a `Move File: a -> b` is complete on its own line; a move is an update without hunks.
    fn whole(&mut self, path: &str, move_to: Option<&str>) {
        let path = path.to_string();
        if path.is_empty() {
            self.errors.push("Operation with empty file path".into());
        } else if let Some(to) = move_to {
            self.operations.push(Operation::Update {
                path,
                move_to: Some(to.to_string()),
                hunks: Vec::new(),
            });
        } else {
            self.operations.push(Operation::Delete { path });
        }
    }
}

fn capture<'a>(pattern: &Regex, line: &'a str) -> Option<&'a str> {
    pattern
        .captures(line)
        .and_then(|found| found.get(1))
        .map(|found| found.as_str())
}

/// The file's new text after the update's hunks, in order, each seeing the text the earlier ones left.
/// The error is the message the model reads: it names the hunk (the caller adds the file) and carries the
/// matcher's own reason, with the nearest lines of the file when the hunk matched nothing.
pub fn apply(content: &str, hunks: &[Hunk]) -> Result<String, String> {
    let mut text = content.to_string();
    for (index, hunk) in hunks.iter().enumerate() {
        let search: Vec<&str> = hunk
            .lines
            .iter()
            .filter(|line| line.prefix != '+')
            .map(|line| line.content.as_str())
            .collect();
        let replace: Vec<&str> = hunk
            .lines
            .iter()
            .filter(|line| line.prefix != '-')
            .map(|line| line.content.as_str())
            .collect();
        // A context-only hunk anchors the model's place, and identical -/+ lines change nothing.
        if !search.is_empty() && search == replace {
            continue;
        }
        let label = hunk
            .context_hint
            .as_deref()
            .map_or("(no hint)".to_string(), |hint| format!("'{hint}'"));
        let fail = |reason: String| format!("hunk {} {label}: {reason}", index + 1);
        let (search, replace) = (search.join("\n"), replace.join("\n"));
        text = if search.is_empty() {
            insert(&text, hunk.context_hint.as_deref(), &replace).map_err(fail)?
        } else {
            replace_hunk(&text, hunk.context_hint.as_deref(), &search, &replace).map_err(fail)?
        };
    }
    Ok(text)
}

/// An addition-only hunk goes after the line of its hint, or at the end when it has none.
fn insert(text: &str, hint: Option<&str>, added: &str) -> Result<String, String> {
    let Some(hint) = hint else {
        return Ok(format!("{}\n{added}\n", text.trim_end_matches('\n')));
    };
    match occurrences(text, hint) {
        0 => Err("addition-only hunk's context hint is not in the file".into()),
        1 => {
            let at = text.find(hint).unwrap_or_default();
            Ok(match text[at..].find('\n') {
                Some(eol) => {
                    let eol = at + eol + 1;
                    format!("{}{added}\n{}", &text[..eol], &text[eol..])
                }
                None => format!("{text}\n{added}"),
            })
        }
        n => Err(format!(
            "addition-only hunk's context hint is ambiguous ({n} occurrences), provide a more unique hint"
        )),
    }
}

/// Replace the hunk's one match. When the whole text does not give one, look again in a window around
/// the hint: a unique match there is the one the hunk means.
fn replace_hunk(
    text: &str,
    hint: Option<&str>,
    search: &str,
    replace: &str,
) -> Result<String, String> {
    let error = match find_and_replace(text, search, replace, false) {
        Ok(found) => return Ok(found.content),
        Err(error) => error,
    };
    let windowed = hint.and_then(|hint| text.find(hint)).map(|at| {
        let from = text.floor_char_boundary(at.saturating_sub(500));
        let to = text.floor_char_boundary((at + 2000).min(text.len()));
        (from, to)
    });
    let error = match windowed {
        Some((from, to)) => match find_and_replace(&text[from..to], search, replace, false) {
            Ok(found) => return Ok(format!("{}{}{}", &text[..from], found.content, &text[to..])),
            Err(error) => error,
        },
        None => error,
    };
    // A re-sent hunk is a no-op: its new text is already there and the old text is gone.
    if already_applied(text, search, replace) {
        return Ok(text.to_string());
    }
    Err(format!("not found: {error}"))
}

fn already_applied(text: &str, search: &str, replace: &str) -> bool {
    replace.trim().len() >= 8
        && text.contains(replace)
        && (search == replace || !text.contains(search))
}

/// Overlapping hits count, so a hint that repeats inside itself is still seen as ambiguous.
fn occurrences(text: &str, pattern: &str) -> usize {
    text.char_indices()
        .filter(|(at, _)| text[*at..].starts_with(pattern))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_hunks(patch: &str) -> Vec<Hunk> {
        match parse(patch).unwrap().remove(0) {
            Operation::Update { hunks, .. } => hunks,
            other => panic!("not an update: {other:?}"),
        }
    }

    #[test]
    fn an_update_parses_into_its_hint_and_prefixed_lines() {
        let patch = "*** Begin Patch\n*** Update File: src/main.py\n@@ def greet @@\n def greet():\n-    print(\"hello\")\n+    print(\"hi\")\n*** End Patch";
        let operations = parse(patch).unwrap();
        let [
            Operation::Update {
                path,
                move_to,
                hunks,
            },
        ] = operations.as_slice()
        else {
            panic!("{operations:?}")
        };
        assert_eq!((path.as_str(), move_to), ("src/main.py", &None));
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].context_hint.as_deref(), Some("def greet"));
        let prefixes: Vec<char> = hunks[0].lines.iter().map(|line| line.prefix).collect();
        assert_eq!(prefixes, [' ', '-', '+']);
    }

    #[test]
    fn an_update_with_two_hunks_keeps_each_hint() {
        let patch = "*** Begin Patch\n*** Update File: f.py\n@@ first @@\n a\n-b\n+c\n@@ second @@\n x\n-y\n+z\n*** End Patch";
        let hunks = update_hunks(patch);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].context_hint.as_deref(), Some("first"));
        assert_eq!(hunks[1].context_hint.as_deref(), Some("second"));
    }

    #[test]
    fn an_add_file_collects_its_plus_lines_with_a_final_newline() {
        let patch = "*** Begin Patch\n*** Add File: new/module.py\n+import os\n+\n+print(\"hello\")\n*** End Patch";
        assert_eq!(
            parse(patch).unwrap(),
            [Operation::Add {
                path: "new/module.py".into(),
                content: "import os\n\nprint(\"hello\")\n".into()
            }]
        );
    }

    #[test]
    fn a_delete_and_a_move_are_complete_on_their_own_line() {
        let patch = "*** Begin Patch\n*** Delete File: old/stuff.py\n*** Move File: old/path.py -> new/path.py\n*** End Patch";
        assert_eq!(
            parse(patch).unwrap(),
            [
                Operation::Delete {
                    path: "old/stuff.py".into()
                },
                Operation::Update {
                    path: "old/path.py".into(),
                    move_to: Some("new/path.py".into()),
                    hunks: vec![]
                },
            ]
        );
    }

    #[test]
    fn move_to_after_an_update_names_the_target_and_paths_lists_both() {
        let patch =
            "*** Begin Patch\n*** Update File: a.py\n*** Move to: b.py\n@@\n-x\n+y\n*** End Patch";
        let operations = parse(patch).unwrap();
        assert_eq!(operations[0].paths(), ["a.py", "b.py"]);
        assert_eq!(update_hunks(patch)[0].lines.len(), 2);
    }

    #[test]
    fn a_patch_over_several_files_parses_into_several_operations() {
        let patch = "*** Begin Patch\n*** Add File: a.py\n+content_a\n*** Delete File: b.py\n*** Update File: c.py\n keep\n-remove\n+add\n*** End Patch";
        let operations = parse(patch).unwrap();
        assert!(matches!(
            &operations[..],
            [
                Operation::Add { .. },
                Operation::Delete { .. },
                Operation::Update { .. }
            ]
        ));
    }

    #[test]
    fn marker_text_in_content_lines_does_not_cut_the_patch() {
        let patch = "*** Begin Patch\n*** Add File: first.md\n+first\n*** Add File: second.md\n+*** Begin Patch\n+*** End Patch\n+after\n*** End Patch";
        let operations = parse(patch).unwrap();
        assert_eq!(operations.len(), 2);
        assert_eq!(
            operations[1],
            Operation::Add {
                path: "second.md".into(),
                content: "*** Begin Patch\n*** End Patch\nafter\n".into()
            }
        );
        let patch = "*** Begin Patch\n*** Update File: guide.md\n@@ section @@\n old line\n *** End Patch\n+new line\n*** End Patch";
        let lines: Vec<(char, String)> = update_hunks(patch)[0]
            .lines
            .iter()
            .map(|l| (l.prefix, l.content.clone()))
            .collect();
        assert_eq!(lines[1], (' ', "*** End Patch".into()));
        assert_eq!(lines[2], ('+', "new line".into()));
    }

    #[test]
    fn an_empty_patch_has_no_operations() {
        assert_eq!(parse("").unwrap(), []);
    }

    #[test]
    fn an_update_without_hunks_is_a_parse_error() {
        let error = parse("*** Begin Patch\n*** Update File: foo.py\n*** End Patch").unwrap_err();
        assert_eq!(error, "Parse error: UPDATE \"foo.py\": no hunks found");
    }

    #[test]
    fn a_crlf_patch_applies_to_an_lf_file() {
        let patch = "*** Begin Patch\r\n*** Update File: f.py\r\n@@\r\n-    x = 1\r\n+    x = 2\r\n*** End Patch\r\n";
        let hunks = update_hunks(patch);
        assert_eq!(
            apply("def f():\n    x = 1\n    return x\n", &hunks).unwrap(),
            "def f():\n    x = 2\n    return x\n"
        );
    }

    #[test]
    fn an_exact_update_replaces_only_the_hunk_and_keeps_the_rest_verbatim() {
        let patch = "*** Begin Patch\n*** Update File: sample.py\n@@ result @@\n     result = 1\n-    return result\n+    return result + 1\n*** End Patch";
        let content =
            "def run():\n    cmd = \"echo a | sed s/a/b/\"\n    result = 1\n    return result";
        assert_eq!(
            apply(content, &update_hunks(patch)).unwrap(),
            "def run():\n    cmd = \"echo a | sed s/a/b/\"\n    result = 1\n    return result + 1"
        );
    }

    #[test]
    fn a_hunk_with_drifted_indentation_still_applies() {
        let patch = "*** Begin Patch\n*** Update File: f.py\n@@ greet @@\n def greet():\n-  print(\"hello\")\n+  print(\"hi\")\n*** End Patch";
        let content = "def greet():\n    print(\"hello\")\n";
        assert_eq!(
            apply(content, &update_hunks(patch)).unwrap(),
            "def greet():\n  print(\"hi\")\n"
        );
    }

    #[test]
    fn an_addition_only_hunk_goes_after_its_hint_line_or_at_the_end() {
        let patch = "*** Begin Patch\n*** Update File: app.py\n@@ def main @@\n+def helper():\n+    return 42\n*** End Patch";
        assert_eq!(
            apply("def main():\n    pass\n", &update_hunks(patch)).unwrap(),
            "def main():\ndef helper():\n    return 42\n    pass\n"
        );
        let patch = "*** Begin Patch\n*** Update File: app.py\n+def new_func():\n+    return True\n*** End Patch";
        assert_eq!(
            apply("existing = True\n", &update_hunks(patch)).unwrap(),
            "existing = True\ndef new_func():\n    return True\n"
        );
    }

    #[test]
    fn a_hunk_in_a_long_file_leaves_every_other_line_alone() {
        let patch = "*** Begin Patch\n*** Update File: big.py\n@@ marker @@\n line_2200\n-old_value\n+new_value\n*** End Patch";
        let mut lines: Vec<String> = (1..=2500).map(|n| format!("line_{n}")).collect();
        lines[2200] = "old_value".into();
        let content = lines.join("\n");
        let applied = apply(&content, &update_hunks(patch)).unwrap();
        assert_eq!(applied.split('\n').count(), 2500);
        assert!(applied.contains("new_value") && !applied.contains("old_value"));
    }

    #[test]
    fn a_hunk_that_does_not_apply_names_the_hunk_and_why() {
        let patch = "*** Begin Patch\n*** Update File: a.py\n@@ first @@\n-first = 1\n+first = 2\n@@ missing @@\n-does_not_exist = 1\n+does_not_exist = 2\n*** End Patch";
        let error = apply(
            "first = 1\ndoes_not_exist_at_all: 3\n",
            &update_hunks(patch),
        )
        .unwrap_err();
        assert!(
            error.starts_with("hunk 2 'missing': not found: Could not find"),
            "{error}"
        );
        assert!(
            error.contains("Did you mean one of these sections?"),
            "{error}"
        );
    }

    #[test]
    fn a_hunk_whose_new_text_is_already_there_is_a_no_op() {
        let patch = "*** Begin Patch\n*** Update File: a.py\n-total = compute(1)\n+total = compute(2)\n*** End Patch";
        assert_eq!(
            apply("total = compute(2)\n", &update_hunks(patch)).unwrap(),
            "total = compute(2)\n"
        );
    }

    #[test]
    fn an_addition_only_hunk_with_an_unknown_or_repeated_hint_is_refused() {
        let patch = "*** Begin Patch\n*** Update File: a.py\n@@ marker @@\n+new\n*** End Patch";
        let hunks = update_hunks(patch);
        assert!(
            apply("nothing here\n", &hunks)
                .unwrap_err()
                .contains("is not in the file")
        );
        assert!(
            apply("marker\nmarker\n", &hunks)
                .unwrap_err()
                .contains("ambiguous (2 occurrences)")
        );
    }
}
