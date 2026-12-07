//! The rules that decide what a terminal command, a file read and a file write may do.
//!
//! No tool and no model live here: the tools ask, these rules answer. The write rules also hold the checked write
//! itself, so the file that was judged is the file that is written. [`rule`] answers the engine's "may I" for its own
//! tools with the same rules, by the tool's name and arguments.

pub(crate) mod command;
pub(crate) mod read;
pub(crate) mod write;

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::ask::Question;
use crate::redact;

/// The answer to the engine's `ask` about one call of its own tools.
pub enum Rule {
    Allow,
    /// Never runs; the text says why, and the model reads it.
    Block(String),
    /// Runs only with the person's yes, asked on a card.
    Card(Question),
}

/// Where a call's paths lead: the folder the engine runs in, against which a relative path resolves, and the LINA
/// home, whose credential stores no tool reads.
pub struct Roots<'a> {
    pub workdir: Option<&'a Path>,
    pub home: &'a Path,
}

/// The engine's tools and what each may do, read from the call's name and arguments alone, never from what the call
/// means. The argument names are those of the engine's own schemas under engine/packages/coding-agent/src. A name the
/// table does not hold is blocked: a new tool of the engine runs only once it has a row here.
pub fn rule(tool: &str, arguments: &Value, roots: &Roots) -> Rule {
    match tool {
        // tools/bash.ts: `command` is the text the shell runs. No secret rides on an engine call, so no name is
        // declared.
        "bash" => match arguments["command"].as_str() {
            Some(text) => match command::verdict(text, &[]) {
                command::Verdict::Runs => Rule::Allow,
                command::Verdict::Asks(hit) => Rule::Card(command_card(text, hit)),
                command::Verdict::Refused(why) => Rule::Block(why.to_owned()),
            },
            None => Rule::Block("bash needs the command as the string `command`.".to_owned()),
        },
        // tools/read.ts: `path`, a file, an internal address or a URL, with a selector after it.
        "read" => match arguments["path"].as_str() {
            Some(raw) => readable(raw, roots),
            None => Rule::Block("read needs the path as the string `path`.".to_owned()),
        },
        // tools/grep.ts: an optional `path` to search in; its `pattern` is a regular expression, not a path.
        // tools/glob.ts (also offered as `find`): an optional `path` and the glob `pattern`, both of which name
        // where it looks. Without a path either searches the folder the engine runs in.
        "grep" => searchable(&[&arguments["path"]], roots),
        "glob" | "find" => searchable(&[&arguments["path"], &arguments["pattern"]], roots),
        // tools/write.ts: `path` and `content`.
        "write" => {
            let bytes = arguments["content"].as_str().map_or(0, str::len);
            match arguments["path"].as_str() {
                Some(raw) => writable(tool, &[raw.to_owned()], bytes, roots),
                None => Rule::Block("write needs the path as the string `path`.".to_owned()),
            }
        }
        // edit/schemas.ts: `path` (with the `rename` of each of `edits` in the patch form), or one `input` text that
        // names its files in header lines.
        "edit" => match edited(arguments) {
            Some(targets) => {
                let bytes = ["input", "new_string"]
                    .iter()
                    .find_map(|name| arguments[name].as_str())
                    .map_or(0, str::len);
                writable(tool, &targets, bytes, roots)
            }
            None => Rule::Block(UNREAD_EDIT.to_owned()),
        },
        // Subagents ask for each of their own calls, waiting, a list of steps and a web search touch no file here.
        "task" | "wait" | "todo" | "web_search" => Rule::Allow,
        _ => Rule::Block(format!("The tool {tool} is not available here.")),
    }
}

/// An edit whose files cannot be read from its arguments never runs: what it would write cannot be checked.
const UNREAD_EDIT: &str = "This edit was not run: the files it changes could not be read from its arguments. Name \
                           each file in the edit's `path`, or in a header line of the patch: `[path#TAG]`, \
                           `*** Update File: path`, `*** Add File: path` or `*** Delete File: path`.";

/// The card of a command the danger rules ask about.
pub(crate) fn command_card(command: &str, hit: command::Hit) -> Question {
    Question::Approval {
        target: command.to_owned(),
        summary: hit.why.to_owned(),
        code: Some(hit.code),
        data: None,
    }
}

/// The card of a write the write rules ask about: `tool` creates or overwrites `raw` with `bytes` bytes.
pub(crate) fn write_card(tool: &str, raw: &str, workdir: Option<&Path>, bytes: usize) -> Question {
    let target = redact::file_content(raw, false);
    let verb = match read::resolve(raw, workdir) {
        Some(path) if path.exists() => "overwrite",
        _ => "create",
    };
    Question::Approval {
        summary: format!("{tool}: {verb} {target} ({bytes} bytes)"),
        target,
        code: None,
        data: None,
    }
}

/// `scheme://`, as an address and not a path has it.
fn scheme(raw: &str) -> Option<&str> {
    let (scheme, _) = raw.split_once("://")?;
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(scheme)
}

fn readable(raw: &str, roots: &Roots) -> Rule {
    match scheme(raw).map(str::to_ascii_lowercase).as_deref() {
        Some("http" | "https") => return Rule::Allow,
        // The engine's other addresses reach files and machines the read rules cannot see through: `file://`,
        // `ssh://`, its vault and its settings among them.
        Some(_) => {
            return Rule::Block(
                "Only a file path or an http or https address can be read here.".to_owned(),
            );
        }
        None => {}
    }
    // A selector follows the path, as `notes.md:10-20` or `data.json?q=.items`; the file without it is what is read.
    let file = raw
        .rfind(':')
        .filter(|&colon| colon > raw.rfind('/').unwrap_or(0));
    let query = raw.find('?');
    let candidates = [Some(raw.len()), file, query]
        .into_iter()
        .flatten()
        .map(|end| &raw[..end]);
    for candidate in candidates {
        if let Some(why) = read_refusal(candidate, roots) {
            return Rule::Block(why);
        }
    }
    Rule::Allow
}

/// A search reads every file under the folder it names, so the folder is checked as a read: the part of the path or
/// pattern before its first wildcard.
fn searchable(paths: &[&Value], roots: &Roots) -> Rule {
    for raw in paths.iter().filter_map(|path| path.as_str()) {
        if scheme(raw).is_some() {
            return Rule::Block("Only a folder on this machine can be searched here.".to_owned());
        }
        let fixed = &raw[..raw.find(['*', '?', '[', '{']).unwrap_or(raw.len())];
        let folder = match fixed.rfind('/') {
            Some(slash) if fixed.len() < raw.len() => &fixed[..=slash],
            _ => fixed,
        };
        if folder.is_empty() {
            continue;
        }
        if let Some(why) = read_refusal(folder, roots) {
            return Rule::Block(why);
        }
    }
    Rule::Allow
}

/// The read rules' refusal of the path, both as written and as it leads through links; a path that does not exist
/// is left to the engine, which reads nothing there.
fn read_refusal(raw: &str, roots: &Roots) -> Option<String> {
    let display = redact::file_content(raw, false);
    let Some(path) = read::resolve(raw, roots.workdir) else {
        return Some(
            "This agent has no working directory, so a relative path cannot be resolved. Use an absolute path."
                .to_owned(),
        );
    };
    let written = read::normalize(&path);
    let led = fs::canonicalize(&path).unwrap_or_else(|_| written.clone());
    [written, led].iter().find_map(|path| {
        read::blocked(path, roots.home).map(|block| error(&block.refusal(&display)))
    })
}

/// The write rules over every file the call writes: a refusal of any blocks the call, else one that asks makes the
/// card.
fn writable(tool: &str, targets: &[String], bytes: usize, roots: &Roots) -> Rule {
    let mut card = None;
    for raw in targets {
        if scheme(raw).is_some() {
            return Rule::Block("Only a file path can be written here.".to_owned());
        }
        if let Err(refusal) = write::authorize(raw, roots.workdir, roots.home) {
            return Rule::Block(error(&refusal));
        }
        if card.is_none() && write::asks(raw, roots.workdir) {
            card = Some(write_card(tool, raw, roots.workdir, bytes));
        }
    }
    card.map_or(Rule::Allow, Rule::Card)
}

/// The files an edit writes, or None when they cannot be read for certain.
fn edited(arguments: &Value) -> Option<Vec<String>> {
    if let Some(path) = arguments["path"].as_str() {
        let mut targets = vec![unwrap_header(path).to_owned()];
        if let Some(edits) = arguments.get("edits") {
            for entry in edits.as_array()? {
                match &entry["rename"] {
                    Value::Null => {}
                    rename => targets.push(rename.as_str()?.to_owned()),
                }
            }
        }
        return Some(targets);
    }
    patched(arguments["input"].as_str()?)
}

/// The files a patch text names: the header lines of the hashline form (`[path#TAG]`, and `MV dest` for a move) and of
/// the apply-patch form (`*** Update File: path` and its kin). Any other `***` line is a form whose files are not read
/// here, so the whole text is refused.
fn patched(input: &str) -> Option<Vec<String>> {
    const NAMED: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    let mut targets = Vec::new();
    for line in input.lines().map(str::trim_end) {
        if matches!(line, "*** Begin Patch" | "*** End Patch") {
            continue;
        }
        if let Some(path) = NAMED.iter().find_map(|named| line.strip_prefix(named)) {
            targets.push(path.trim().to_owned());
        } else if line.starts_with("***") {
            return None;
        } else if line.starts_with('[') && line.ends_with(']') {
            targets.push(unwrap_header(line).to_owned());
        } else if let Some(destination) = line.strip_prefix("MV ") {
            targets.push(destination.trim().to_owned());
        }
    }
    (!targets.is_empty() && targets.iter().all(|target| !target.is_empty())).then_some(targets)
}

/// `[path#TAG]` or `[path]` to the path, as the engine reads a hashline header (tools/hashline-header-path.ts); any
/// other text as it is.
fn unwrap_header(text: &str) -> &str {
    let Some(inner) = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return text;
    };
    match inner.rsplit_once('#') {
        Some((path, tag))
            if !path.is_empty() && tag.len() == 4 && tag.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            path
        }
        _ if !inner.is_empty() && !inner.contains('#') => inner,
        _ => text,
    }
}

/// The words of a refusal object.
fn error(refusal: &Value) -> String {
    refusal["error"]
        .as_str()
        .map_or_else(|| refusal.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    struct Place {
        workdir: PathBuf,
        home: PathBuf,
    }

    fn place(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!(
            "lina-core-rule-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (workdir, home) = (root.join("work"), root.join("home"));
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&home).unwrap();
        Place {
            workdir: fs::canonicalize(workdir).unwrap(),
            home: fs::canonicalize(home).unwrap(),
        }
    }

    fn ruled(place: &Place, tool: &str, arguments: Value) -> Rule {
        let roots = Roots {
            workdir: Some(&place.workdir),
            home: &place.home,
        };
        rule(tool, &arguments, &roots)
    }

    fn blocked(rule: Rule) -> String {
        match rule {
            Rule::Block(why) => why,
            Rule::Allow => panic!("allowed"),
            Rule::Card(_) => panic!("asked"),
        }
    }

    fn card(rule: Rule) -> String {
        match rule {
            Rule::Card(question) => question.asked().what,
            Rule::Allow => panic!("allowed"),
            Rule::Block(why) => panic!("blocked: {why}"),
        }
    }

    #[test]
    fn a_hardline_command_is_blocked_with_the_rules_reason() {
        let place = place("hardline");
        let why = blocked(ruled(&place, "bash", json!({"command": "rm -rf /"})));
        let command::Verdict::Refused(expected) = command::verdict("rm -rf /", &[]) else {
            panic!("the floor refuses rm -rf /");
        };
        assert_eq!(why, expected);
    }

    #[test]
    fn a_command_the_danger_rules_ask_about_is_a_card_and_a_plain_one_runs() {
        let place = place("asking");
        let text = "git push --force origin main";
        let command::Verdict::Asks(hit) = command::verdict(text, &[]) else {
            panic!("a force push asks");
        };
        assert_eq!(
            card(ruled(&place, "bash", json!({"command": text}))),
            hit.why
        );
        assert!(matches!(
            ruled(&place, "bash", json!({"command": "ls -la"})),
            Rule::Allow
        ));
        blocked(ruled(&place, "bash", json!({"cmd": "ls"})));
    }

    #[test]
    fn a_read_of_an_environment_file_is_blocked_even_behind_a_selector() {
        let place = place("read");
        fs::write(place.workdir.join(".env"), "TOKEN=x\n").unwrap();
        fs::write(place.workdir.join("notes.md"), "hello\n").unwrap();
        for path in [".env", ".env:1-5", ".env?raw=1"] {
            let why = blocked(ruled(&place, "read", json!({"path": path})));
            assert!(why.contains("environment file"), "{path}: {why}");
        }
        assert!(matches!(
            ruled(&place, "read", json!({"path": "notes.md:1-2"})),
            Rule::Allow
        ));
        assert!(matches!(
            ruled(&place, "read", json!({"path": "https://example.com/a"})),
            Rule::Allow
        ));
        blocked(ruled(&place, "read", json!({"path": "file:///etc/hosts"})));
    }

    #[test]
    fn a_search_in_a_credential_store_is_blocked() {
        let place = place("search");
        let store = place.home.join("vault");
        fs::create_dir_all(&store).unwrap();
        let inside = store.to_str().unwrap();
        let why = blocked(ruled(
            &place,
            "grep",
            json!({"pattern": "key", "path": inside}),
        ));
        assert!(why.contains("credential store"), "{why}");
        let pattern = format!("{inside}/**/*.json");
        blocked(ruled(&place, "glob", json!({"pattern": pattern})));
        assert!(matches!(
            ruled(&place, "grep", json!({"pattern": "key"})),
            Rule::Allow
        ));
    }

    #[test]
    fn a_write_to_a_credential_file_is_blocked_with_the_rules_reason() {
        let place = place("credential");
        let raw = place.home.join(".env");
        let raw = raw.to_str().unwrap();
        let Err(refusal) = write::authorize(raw, Some(&place.workdir), &place.home) else {
            panic!("the write rules refuse the home's .env");
        };
        let why = blocked(ruled(
            &place,
            "write",
            json!({"path": raw, "content": "{}"}),
        ));
        assert_eq!(why, error(&refusal));
    }

    #[test]
    fn a_write_to_an_instruction_file_is_a_card_and_a_plain_write_is_allowed() {
        let place = place("instruction");
        let what = card(ruled(
            &place,
            "write",
            json!({"path": "AGENTS.md", "content": "be kind"}),
        ));
        assert_eq!(what, "write: create AGENTS.md (7 bytes)");
        assert!(matches!(
            ruled(&place, "write", json!({"path": "notes.md", "content": "x"})),
            Rule::Allow
        ));
    }

    #[test]
    fn an_edit_reads_its_files_from_its_path_or_its_patch_headers() {
        let place = place("edit");
        let replace = json!({"path": "AGENTS.md", "old_string": "a", "new_string": "b"});
        card(ruled(&place, "edit", replace));
        let hashline = json!({"input": "*** Begin Patch\n[notes.md#1A2B]\nPUT 1.=1:\n+x\nMV AGENTS.md\n*** End Patch"});
        card(ruled(&place, "edit", hashline));
        let apply = json!({"input": "*** Begin Patch\n*** Update File: notes.md\n@@\n-a\n+b\n*** End Patch"});
        assert!(matches!(ruled(&place, "edit", apply), Rule::Allow));
        let unknown = json!({"input": "*** Replace Block: fn main\n+fn main() {}"});
        assert_eq!(blocked(ruled(&place, "edit", unknown)), UNREAD_EDIT);
        assert_eq!(
            blocked(ruled(&place, "edit", json!({"input": "PUT 1.=1:\n+x"}))),
            UNREAD_EDIT
        );
    }

    #[test]
    fn the_tools_that_touch_no_file_are_allowed() {
        let place = place("free");
        for tool in ["task", "wait", "todo", "web_search"] {
            assert!(
                matches!(ruled(&place, tool, json!({})), Rule::Allow),
                "{tool}"
            );
        }
    }

    #[test]
    fn a_tool_the_table_does_not_name_is_blocked() {
        let place = place("unknown");
        let why = blocked(ruled(
            &place,
            "browser",
            json!({"url": "https://example.com"}),
        ));
        assert_eq!(why, "The tool browser is not available here.");
    }
}
