//! Command text normalization before pattern matching. Detection-only: the command that runs
//! is never rewritten.

use std::sync::LazyLock;

use regex::{Captures, Regex};

/// ECMA-48 escape sequences and 8-bit C1 controls.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"(?s)\x1b(?:\[[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]|\][\s\S]*?(?:\x07|\x1b\\)|[PX^_][\s\S]*?(?:\x1b\\)|[\x20-\x2f]+[\x30-\x7e]|[\x30-\x7e])|\x9b[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]|\x9d[\s\S]*?(?:\x07|\x9c)|[\x80-\x9f]",
    )
});
static CONTINUATION: LazyLock<Regex> = LazyLock::new(|| compile(r"\\\r?\n"));
static ESCAPE: LazyLock<Regex> = LazyLock::new(|| compile(r"\\([^\n])"));
/// As [`ESCAPE`], leaving `\$` and a backslashed backtick escaped: the shell expands neither.
static ESCAPE_BUT_EXPANSION: LazyLock<Regex> = LazyLock::new(|| compile(r"\\([^\n$`])"));
static EMPTY_QUOTES: LazyLock<Regex> = LazyLock::new(|| compile(r#"''|"""#));
static IFS: LazyLock<Regex> = LazyLock::new(|| compile(r"\$\{IFS\b[^}]*\}|\$IFS\b"));
/// git's options before its subcommand (git(1) OPTIONS), each with its value, up to the blank before
/// the subcommand. A value is one shell word on the same line.
static GIT_GLOBAL_OPTIONS: LazyLock<Regex> = LazyLock::new(|| {
    let value = r#"(?:"[^"\n]*"|'[^'\n]*'|[^\s"';|&<>()])+"#;
    compile(&format!(
        r"(?i)\b(git)(?:[ \t]+(?:-c[ \t]+{value}|--(?:git-dir|work-tree|namespace|config-env|attr-source|super-prefix)(?:=|[ \t]+){value}|--exec-path(?:={value})?|--list-cmds={value}|-p|--(?:paginate|no-pager|bare|no-replace-objects|no-lazy-fetch|no-optional-locks|no-advice|literal-pathspecs|glob-pathspecs|noglob-pathspecs|icase-pathspecs|html-path|man-path|info-path)))+([ \t])"
    ))
});
/// One regex per spelling of the user's home (`$HOME` and its real path), longest first. HOME is
/// read once: the core's own HOME does not change while it runs.
static HOME_FOLDS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let home = std::env::var("HOME").unwrap_or_default();
    let real = std::fs::canonicalize(&home)
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok());
    let mut paths: Vec<String> = Vec::new();
    for path in [Some(home), real].into_iter().flatten() {
        if !path.is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths.sort_by_key(|p| std::cmp::Reverse(p.chars().count()));
    paths.iter().filter_map(|p| home_fold(p)).collect()
});

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern)
        .unwrap_or_else(|e| panic!("danger normalisation pattern does not compile: {e}"))
}

/// `path` as a directory prefix with at least one more component after it, any separators. `None`
/// for a path of fewer than two components, so a HOME of `/` or `/root` cannot rewrite every path.
fn home_fold(path: &str) -> Option<Regex> {
    let components: Vec<String> = path
        .split(['/', '\\'])
        .filter(|c| !c.is_empty())
        .map(regex::escape)
        .collect();
    (components.len() >= 2).then(|| {
        compile(&format!(
            r#"[/\\]*{}(?P<tail>(?:[/\\][^/\\\s'"`;|&<>()]*)+)"#,
            components.join(r"[/\\]+")
        ))
    })
}

/// Undo the spellings that hide a command from the patterns. The order matters: continuations go
/// before the escape strip, whose `[^\n]` would leave the backslash wedged between two tokens.
pub(super) fn normalize(command: &str) -> String {
    normalize_with(command, &ESCAPE)
}

/// As [`normalize`], keeping `\$` and a backslashed backtick, for a rule that asks whether the shell puts something
/// in a word (lina#574). The other rules read [`normalize`], which an inner shell's escapes must not hide from.
pub(super) fn normalize_keeping_expansion_escapes(command: &str) -> String {
    normalize_with(command, &ESCAPE_BUT_EXPANSION)
}

fn normalize_with(command: &str, escape: &Regex) -> String {
    let mut text = if command
        .chars()
        .any(|c| c == '\x1b' || ('\u{80}'..='\u{9f}').contains(&c))
    {
        ANSI.replace_all(command, "").into_owned()
    } else {
        command.to_owned()
    };
    text.retain(|c| c != '\0');
    text = CONTINUATION.replace_all(&text, "").into_owned();
    // `/home/me/.bashrc` must meet the `~/.bashrc` rules.
    for fold in HOME_FOLDS.iter() {
        text = fold
            .replace_all(&text, |c: &Captures| {
                format!("~{}", c["tail"].replace('\\', "/"))
            })
            .into_owned();
    }
    // `r\m` and `r''m` run as `rm`; `${IFS}` runs as a blank.
    text = escape.replace_all(&text, "${1}").into_owned();
    text = EMPTY_QUOTES.replace_all(&text, "").into_owned();
    IFS.replace_all(&text, " ").into_owned()
}

/// `text` with git's global options dropped, so `git -C dir push --force` meets the `git push` rules.
/// Matched as an extra variant: the dropped values may hold text other rules need to see.
pub(super) fn drop_git_global_options(text: &str) -> String {
    GIT_GLOBAL_OPTIONS
        .replace_all(text, "${1}${2}")
        .into_owned()
}

/// Lowercase every word except those starting with `-`, so case-sensitive flags (`git branch -D`,
/// `curl -d` against `-D`) keep their case while commands and paths match case-insensitively.
pub(super) fn lower_preserving_flags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let blank = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..blank]);
        rest = &rest[blank..];
        let word_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..word_len];
        if word.starts_with('-') {
            out.push_str(word);
        } else {
            out.push_str(&word.to_lowercase());
        }
        rest = &rest[word_len..];
    }
    out
}
