//! What the keeper reads from a command's text (lina#609): whether it only reads, and which paths it names.
//!
//! Neither is a safety rail. A command's targets cannot be known before it runs (a variable, a script, a program
//! that deletes without `rm`), so the keeper keeps the whole folder a command may write, and this only spares it
//! that work for a short list of commands that change nothing, and adds the paths a command names outside that
//! folder. A word this module misreads makes the keeper keep more or ask, never less.

use regex::Regex;
use std::sync::LazyLock;

use super::scan::{command_starts, next_char, read_word, skip_space, strip_word_syntax};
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

#[derive(Default)]
pub(crate) struct ShellEffects {
    /// Output redirection targets (excluding stream duplications and standard sink devices).
    pub redirects: Vec<String>,
    /// Whether any command (including inside `sh -c`/`bash -c` or `eval` payloads) changes directory.
    pub changes_dir: bool,
}

/// Output redirections and directory changes across `text`, recursing into `sh -c`/`bash -c` and `eval` payloads.
pub(crate) fn shell_effects(text: &str) -> ShellEffects {
    let mut out = ShellEffects::default();
    collect_shell_effects(text, 4, &mut out);
    out
}

fn collect_shell_effects(text: &str, depth: usize, out: &mut ShellEffects) {
    let cleaned = DUPS.replace_all(text, " ");
    let runs: Vec<usize> = command_words(&cleaned)
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    for start in command_starts(&cleaned) {
        let (mut pos, mut is_eval) = (start, false);
        while pos < cleaned.len() {
            let at = skip_space(&cleaned, pos);
            let len = match cleaned[at..].strip_prefix("&>") {
                Some(rest) => Some(2 + usize::from(rest.starts_with('>'))),
                None => redirection_len(&cleaned[at..]),
            };
            if let Some(len) = len {
                let (ws, we) = read_word(&cleaned, at + len);
                pos = we;
                let op = cleaned[at..at + len].trim_start_matches(|c: char| c.is_ascii_digit());
                let target = strip_word_syntax(&cleaned[ws..we]);
                let duplicates =
                    op == ">&" && (target == "-" || target.chars().all(|c| c.is_ascii_digit()));
                if op.contains('>')
                    && !duplicates
                    && !target.is_empty()
                    && !matches!(target.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr")
                {
                    out.redirects.push(target);
                }
                continue;
            }
            let (ws, we) = read_word(&cleaned, at);
            // A redirect may stand after a group, a substitution or a `case` pattern: `(a) >file`.
            if ws == we && cleaned[ws..].starts_with(['(', ')']) {
                pos = ws + 1;
                continue;
            }
            if ws == we || cleaned[ws..].starts_with('#') {
                break;
            }
            pos = we;
            let word = strip_word_syntax(&cleaned[ws..we]);
            if runs.contains(&ws) {
                if matches!(word.as_str(), "cd" | "pushd" | "popd") {
                    out.changes_dir = true;
                }
                is_eval = word == "eval";
            } else if is_eval {
                if depth > 0 {
                    collect_shell_effects(&word, depth - 1, out);
                } else {
                    out.changes_dir = true;
                }
            }
        }
    }
    for payload in shell_payloads(&cleaned) {
        if depth > 0 {
            collect_shell_effects(&payload, depth - 1, out);
        } else {
            out.changes_dir = true;
        }
    }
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
        // An option the shell still expands (`-{delete,print}`, `-del*`) may become one of them when it runs.
        "find" => !args.iter().any(|a| {
            FIND_ACTS.contains(&a.as_str())
                || (a.starts_with('-') && a.contains(['{', '*', '?', '[']))
        }),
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

/// Text in which a word at a command's start may be data, or be named again without its path: arrays, substitutions,
/// `case` patterns, tests, here-documents and what the shell keeps of the command before.
const UNSURE: &[&str] = &["(", ")", "`", "<<", "[[", "$_", "${_", "BASH_"];
/// Words with which the text can give a command another meaning, or run it later.
const UNSURE_WORDS: &[&str] = &["alias", "coproc", "eval", "function", "trap"];

/// `text` with `:` in the place of each program that `leave_out` picks: the first word of a command, or the word right
/// after a first word `bash` or `python3`. A program behind an option, a variable assignment or a wrapper such as `env`
/// stays, and so does every other place the same path is written.
pub fn without_programs(text: &str, leave_out: impl Fn(&str) -> bool) -> String {
    if UNSURE.iter().any(|mark| text.contains(mark))
        || text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| UNSURE_WORDS.contains(&word))
    {
        return text.to_owned();
    }
    let mut spans: Vec<(usize, usize)> = command_starts(text)
        .into_iter()
        // `>& file` and `>| file` redirect: the `&` or `|` in them ends no command. A `{` can be a plain argument.
        .filter(|&start| {
            let before = text[..start].trim_end();
            ![">&", "<&", ">|", "{"]
                .iter()
                .any(|op| before.ends_with(op))
        })
        .map(|start| {
            let first = read_word(text, start);
            if ["bash", "python3"].contains(&&text[first.0..first.1]) {
                read_word(text, first.1)
            } else {
                first
            }
        })
        .filter(|&(ws, we)| leave_out(&strip_word_syntax(&text[ws..we])))
        .collect();
    spans.sort_unstable();
    spans.dedup();
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    for (ws, we) in spans {
        out.push_str(&text[at..ws]);
        out.push(':');
        at = we;
    }
    out.push_str(&text[at..]);
    out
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
    // The pattern wants a space or a quote before a path, so a redirect such as `>/tmp/a` is read by the shell's rules.
    let redirects = shell_effects(text).redirects;
    let words = words.chain(
        redirects
            .iter()
            .filter(|r| r.starts_with(['/', '~', '$']) || r.contains(".."))
            .map(|r| (r.as_str(), false)),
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

/// The words of `text` that may be paths under the folder it runs in, such as `build/notes.txt`, read as the shell
/// reads them: quotes and escapes removed and the parts of one word joined, so `'build/my 'notes.txt` is
/// `build/my notes.txt`. A word that holds more words, such as the script of `bash -c` or a `$(...)`, is read again, and the value
/// after the `=` of a word is one too. Most are not paths at all, so the caller keeps those that exist. A glob or a
/// variable ends the word as in [`named`]; a word starting with `/`, `~`, `$` or `-` and a URL are no such path.
pub fn relative(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    relative_words(text, &mut found);
    found
}

fn relative_words(text: &str, found: &mut Vec<String>) {
    let mut pos = 0;
    while pos < text.len() {
        let (ws, we) = read_word(text, pos);
        if ws == we {
            // An operator such as `;`, `&&`, `>` or `(`, which ends a word as a space does.
            pos = if ws < text.len() {
                next_char(text, ws)
            } else {
                ws
            };
            continue;
        }
        pos = we;
        let raw = &text[ws..we];
        let word = strip_word_syntax(raw);
        // A quoted script holds words of its own, and so does the command of a `$(...)` or backtick substitution, read
        // from the raw word so its own quotes still join its words. Each pass removes quotes or a substitution's
        // opening, so the reading ends.
        if word != raw && word.contains(|c: char| c.is_whitespace() || "'\";&|<>()".contains(c)) {
            relative_words(&word, found);
        }
        let opened = raw.replace("$(", "  ").replace('`', " ");
        if opened != raw {
            relative_words(&opened, found);
        }
        let value = word.split_once('=').map(|(_, v)| v);
        for word in std::iter::once(word.as_str()).chain(value) {
            if word.starts_with(['/', '~', '$', '-']) || word.contains("://") {
                continue;
            }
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
    }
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
                     "ls; rm x", "X=1", "cat <(rm x)", "find . -{delete,print}", "find . -del*", "find . -exec[d]ir rm {} +"] {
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
    fn a_relative_word_is_read_whole_and_inside_a_script() {
        for (text, path) in [
            ("rm 'build/my 'notes.txt", "build/my notes.txt"),
            ("rm build/my\\ notes.txt", "build/my notes.txt"),
            ("printf x>build/a&&rm build/b", "build/b"),
            ("bash -c 'rm \"build/my notes.txt\"'", "build/my notes.txt"),
            ("python3 -c \"import shutil; shutil.rmtree('build/out')\"", "build/out"),
            ("tool --out=build/c", "build/c"),
            ("echo $(rm build/d)", "build/d"),
            ("echo \"`rm 'build/my e'`\"", "build/my e"),
            ("rm build/*.o", "build"),
        ] {
            assert!(relative(text).iter().any(|w| w == path), "{text}: {:?}", relative(text));
        }
        assert_eq!(relative("curl https://example.com/a -o /srv/a ~/x $HOME/y"), ["curl"]);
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
