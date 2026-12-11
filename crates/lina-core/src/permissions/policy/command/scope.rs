//! What the keeper reads from a command's text (lina#609): whether it only reads, and which paths it names.
//!
//! Neither is a safety rail. A command's targets cannot be known before it runs (a variable, a script, a program
//! that deletes without `rm`), so the keeper keeps the whole folder a command may write, and this only spares it
//! that work for a short list of commands that change nothing, and adds the paths a command names outside that
//! folder. A word this module misreads makes the keeper keep more or ask, never less.

use regex::Regex;
use std::sync::LazyLock;

use super::scan::{command_starts, read_word, skip_space, strip_word_syntax};
use super::words::{command_words, redirection_len, shell_payloads};

/// Programs that change nothing, with the options [`reads`] rules out.
const READERS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "rg", "pwd", "echo", "printf",
    "true", "which", "stat", "file", "du", "df", "tree", "diff", "cmp", "jq", "basename",
    "dirname", "realpath", "readlink", "whoami", "id", "date", "uname", "hostname", "cd", "find",
    "git",
];
const GIT_READS: &[&str] = &[
    "status",
    "log",
    "diff",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
];
/// `find` options that delete, run a program, or write a file.
const FIND_ACTS: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// Whether every part of `text` is a command from [`READERS`] that writes no file. A substitution, a shell started
/// with a script, or a part this cannot read makes it false.
pub fn read_only(text: &str) -> bool {
    // `2>&1` and `>&-` copy or close a stream and write no file; the `&` in them is no separator.
    let text = &*DUPS.replace_all(text, " ");
    if ["$(", "`", "<(", ">("].iter().any(|s| text.contains(s)) || !shell_payloads(text).is_empty()
    {
        return false;
    }
    let runs: Vec<usize> = command_words(text).into_iter().map(|(s, _)| s).collect();
    let starts = command_starts(text);
    !starts.is_empty()
        && starts.into_iter().all(|start| {
            simple(text, start, &runs).is_some_and(|(words, writes)| !writes && reads(&words))
        })
}

/// The words of the simple command at `start`, from its program on, and whether a redirection of it writes a file.
fn simple(text: &str, start: usize, runs: &[usize]) -> Option<(Vec<String>, bool)> {
    let (mut words, mut pos, mut writes) = (Vec::new(), start, false);
    while pos < text.len() {
        let at = skip_space(text, pos);
        let len = match text[at..].strip_prefix("&>") {
            Some(rest) => Some(2 + usize::from(rest.starts_with('>'))),
            None => redirection_len(&text[at..]),
        };
        if let Some(len) = len {
            let (ws, we) = read_word(text, at + len);
            pos = we;
            let op = text[at..at + len].trim_start_matches(|c: char| c.is_ascii_digit());
            let target = strip_word_syntax(&text[ws..we]);
            let duplicates =
                op == ">&" && (target == "-" || target.chars().all(|c| c.is_ascii_digit()));
            if op.contains('>')
                && !duplicates
                && !matches!(target.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr")
            {
                writes = true;
            }
            continue;
        }
        let (ws, we) = read_word(text, at);
        if ws == we || text[ws..].starts_with('#') {
            break;
        }
        pos = we;
        words.push((ws, strip_word_syntax(&text[ws..we])));
    }
    let run = words.iter().rposition(|(at, _)| runs.contains(at))?;
    Some((
        words.into_iter().skip(run).map(|(_, w)| w).collect(),
        writes,
    ))
}

fn reads(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    match program.rsplit('/').next().unwrap_or_default() {
        "find" => !args.iter().any(|a| FIND_ACTS.contains(&a.as_str())),
        "rg" => !args.iter().any(|a| a.starts_with("--pre")),
        "git" => {
            let mut rest = args.iter();
            let sub = loop {
                match rest.next().map(String::as_str) {
                    Some("-C" | "-c") => {
                        rest.next();
                    }
                    Some("--no-pager") => {}
                    other => break other,
                }
            };
            sub.is_some_and(|s| GIT_READS.contains(&s)) && !rest.any(|a| a.starts_with("--output"))
        }
        p => READERS.contains(&p),
    }
}

static DUPS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d*[<>]&(?:\d+|-)").expect("the pattern compiles"));

/// A path written anywhere in the text, quoted or not: absolute, under `~`, `$HOME` or `$TMPDIR`, a relative path
/// that climbs with `..`, or `..` itself. A path after `:` that starts with `//` is a URL's.
static PATHS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?:^|[\s'"=:(])("#,
        r#"(?:~|\$HOME|\$\{HOME\}|\$TMPDIR|\$\{TMPDIR\}|\.\.)?/[^\s'"`;|&<>()]*"#,
        r#"|[^\s'"`;|&<>()=/$~-][^\s'"`;|&<>()=]*/\.\.(?:/[^\s'"`;|&<>()]*)?"#,
        r#"|~|\.\.)"#,
    ))
    .expect("the path pattern compiles")
});

/// A word that starts as a path under the folder the command runs in would: no `/`, `~`, `$` or `-` first. It may
/// follow a redirection or a separator with no space (`>build/notes.txt`).
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[\s'"=:(<>|;&])([^\s'"`;|&<>()=/$~-][^\s'"`;|&<>()=]*)"#)
        .expect("the relative pattern compiles")
});

/// A quoted word, whose spaces are part of it.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""((?:[^"\\]|\\.)*)"|'([^']*)'"#).expect("the quoted pattern compiles")
});

/// The quoted words of `text` that hold a space and read as a path, whole: [`PATHS`] ends a path at a space.
fn quoted_paths(text: &str) -> Vec<String> {
    QUOTED
        .captures_iter(text)
        .filter_map(|c| match (c.get(1), c.get(2)) {
            (Some(d), _) => Some(d.as_str().replace("\\\"", "\"").replace("\\\\", "\\")),
            (_, Some(q)) => Some(q.as_str().to_owned()),
            _ => None,
        })
        .filter(|w| w.contains(char::is_whitespace))
        .filter(|w| {
            PATHS
                .captures(w)
                .and_then(|c| c.get(1))
                .is_some_and(|m| m.start() == 0)
        })
        .collect()
}

/// The paths `text` names, as written. A glob, a variable or braces end the path where they start, so a word names
/// the folder it reaches into.
pub fn named(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let quoted = quoted_paths(text);
    // `//` after a `:` starts a URL's host; anywhere else it is the root, as many slashes as written.
    let words = quoted.iter().map(|w| (w.as_str(), false)).chain(
        PATHS
            .captures_iter(text)
            .filter_map(|c| c.get(1))
            .map(|m| (m.as_str(), text[..m.start()].ends_with(':'))),
    );
    for (word, after_colon) in words {
        if word.starts_with("//") && after_colon {
            continue;
        }
        let word = match word.trim_start_matches('/') {
            rest if word.starts_with("//") => &word[word.len() - rest.len() - 1..],
            _ => word,
        };
        let (lead, rest) = ["$HOME", "${HOME}", "$TMPDIR", "${TMPDIR}"]
            .iter()
            .find_map(|k| word.strip_prefix(k).map(|r| (*k, r)))
            .unwrap_or(("", word));
        let cut = rest.find(['*', '?', '[', '{', '$']).unwrap_or(rest.len());
        let path = format!("{lead}{}", &rest[..cut]);
        let path = match path.rfind('/') {
            Some(at) if cut < rest.len() => path[..at.max(1)].to_owned(),
            _ => path,
        };
        if !path.is_empty() && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// The words of `text` that may be paths under the folder it runs in, as written, such as `build/notes.txt` or
/// `notes.txt`, and a quoted one whole with its spaces; most are not paths at all, so the caller keeps those that
/// exist. A glob or a variable ends the word as in [`named`], and a URL is no path.
pub fn relative(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let quoted: Vec<String> = QUOTED
        .captures_iter(text)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_owned())
        .filter(|w| w.contains(char::is_whitespace) && !w.starts_with(['/', '~', '$', '-']))
        .collect();
    let words = RELATIVE
        .captures_iter(text)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str());
    for word in quoted
        .iter()
        .map(String::as_str)
        .chain(words)
        .filter(|w| !w.contains("://"))
    {
        let cut = word.find(['*', '?', '[', '{', '$']).unwrap_or(word.len());
        let path = match word[..cut].rfind('/') {
            Some(at) if cut < word.len() => &word[..at],
            None if cut < word.len() => "",
            _ => &word[..cut],
        };
        if !path.is_empty() && !found.iter().any(|f| f == path) {
            found.push(path.to_owned());
        }
    }
    found
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn only_commands_that_change_nothing_are_read_only() {
        for text in ["ls -la", "cat a.txt | grep x | wc -l", "git status", "git -C repo log --oneline -5", "rg foo src 2>/dev/null",
                     "find . -name '*.rs'", "cd sub && ls", "echo hi", "head -5 f 2>&1"] {
            assert!(read_only(text), "{text}");
        }
        for text in ["rm x", "echo hi > f", "cat a >> b", "find . -delete", "find . -exec rm {} +", "git push", "git diff --output=x",
                     "ls $(rm x)", "ls `rm x`", "bash -c 'ls'", "python3 -c 'import os'", "sort -o f f", "rg --pre sh x",
                     "ls; rm x", "X=1", "cat <(rm x)"] {
            assert!(!read_only(text), "{text}");
        }
    }

    #[test]
    fn a_path_with_more_than_one_leading_slash_is_the_root_s_and_a_url_s_host_is_not() {
        assert_eq!(named("rm //tmp/external ///srv/x"), ["/tmp/external", "/srv/x"]);
        assert_eq!(named("curl https://example.com/a -o /srv/a"), ["/srv/a"]);
    }

    #[test]
    fn a_quoted_path_keeps_its_spaces() {
        let found = named(r#"rm -rf "/srv/old files" '/srv/my notes/a b.txt' "$HOME/x y/*" "not a path""#);
        for p in ["/srv/old files", "/srv/my notes/a b.txt", "$HOME/x y"] {
            assert!(found.iter().any(|f| f == p), "{p}: {found:?}");
        }
        assert!(!found.iter().any(|f| f.contains("not a")), "{found:?}");
    }

    #[test]
    fn named_paths_are_found_wherever_they_are_written() {
        for (text, paths) in [
            ("rm -rf /srv/app/data", &["/srv/app/data"][..]),
            ("D=/srv/app; rm -rf $D/data", &["/srv/app"]),
            ("python3 -c \"import shutil; shutil.rmtree('/srv/old')\"", &["/srv/old"]),
            ("rm ~/notes.txt \"$HOME/x y\"", &["$HOME/x y", "~/notes.txt", "$HOME/x"]),
            ("ls /srv/app/*.tmp | xargs rm", &["/srv/app"]),
            ("rm -r ../sibling", &["../sibling"]),
            ("curl -o out https://example.com/a/b", &[]),
            ("./configure --prefix=/opt/tool", &["/opt/tool"]),
            ("rm link/../victim", &["link/../victim"]),
        ] {
            assert_eq!(named(text), paths, "{text}");
        }
    }
}
