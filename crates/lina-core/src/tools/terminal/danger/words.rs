//! Command words and the `sh -c` payloads they carry, ported from `_iter_shell_command_word_spans`,
//! `_execution_flag_findings` and `_bash_exec_payload` in `tools/approval_detection.py`.

use super::scan::{self, Kind, Opts};

const SHELLS: &[&str] = &["bash", "sh", "zsh", "ksh", "dash"];
/// Commands whose quoted argument is code, not prose.
const SHELL_CARRIERS: &[&str] = &["eval", "sh", "bash", "zsh", "ksh", "dash", "source", "."];
/// Words that run the next word as a command (`sudo bash -c ...`).
const WRAPPERS: &[&str] = &[
    "sudo", "env", "exec", "nohup", "setsid", "time", "command", "builtin", "nice", "timeout",
    "stdbuf", "ionice", "chrt", "taskset", "chroot",
];
const BASH_OPTIONS_WITH_ARG: &[&str] = &["-O", "+O", "-o", "+o", "--init-file", "--rcfile"];
const BASH_SHORT_OPTION_LETTERS: &str = "ilrsDcabefhkmnptuvxBCEHPTOo";

/// A wrapper's options that take the next word as their value, so that word is not the command.
fn options_with_arg(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "chroot" => &["--groups", "--userspec"],
        "sudo" => &[
            "-c",
            "--close-from",
            "-g",
            "--group",
            "-h",
            "--host",
            "-p",
            "--prompt",
            "-u",
            "--user",
        ],
        "env" => &[
            "-a",
            "--argv0",
            "-C",
            "--chdir",
            "-S",
            "--split-string",
            "-u",
            "--unset",
        ],
        "exec" => &["-a"],
        "nice" => &["-n", "--adjustment"],
        "time" => &["-f", "--format", "-o", "--output"],
        "timeout" => &["-k", "--kill-after", "-s", "--signal"],
        "stdbuf" => &["-e", "--error", "-i", "--input", "-o", "--output"],
        "ionice" => &["-c", "--class", "-n", "--classdata"],
        _ => &[],
    }
}

/// Options after which the wrapper only queries (`command -v x`, `taskset -p 1`) and runs nothing.
fn non_executing_options(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "command" => &["-v", "-V"],
        "chrt" | "taskset" => &["-p", "--pid"],
        "ionice" => &["-p", "--pid", "--pgid", "--uid"],
        _ => &[],
    }
}

fn positional_args(wrapper: &str) -> usize {
    usize::from(matches!(wrapper, "chroot" | "chrt" | "taskset" | "timeout"))
}

/// The lowercased basename a command word names, after quotes and escapes are removed.
fn command_name(word: &str) -> String {
    let word = unquote(word);
    word.rsplit('/').next().unwrap_or_default().to_lowercase()
}

fn unquote(word: &str) -> String {
    let once = scan::strip_word_syntax(word);
    if once == word {
        once
    } else {
        scan::strip_word_syntax(&once)
    }
}

/// `NAME=value`: an assignment before the command, not the command.
pub(super) fn is_assignment(word: &str) -> bool {
    let name_len = word
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    name_len > 0
        && !word.as_bytes()[0].is_ascii_digit()
        && word.as_bytes().get(name_len) == Some(&b'=')
        && !word[name_len..].contains('\n')
}

/// Length of a redirection operator at the start of `text` (`2>`, `>>`, `<&`, ...).
pub(super) fn redirection_len(text: &str) -> Option<usize> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &text[digits..];
    let op = [">>", "<<", "<>", ">&", "<&", ">|"]
        .iter()
        .find(|op| rest.starts_with(**op))
        .map(|op| op.len());
    op.or_else(|| rest.starts_with(['<', '>']).then_some(1))
        .map(|len| digits + len)
}

/// Spans of the words that may be executables: each command start's first word, and the word a
/// wrapper runs, past its options, `NAME=value` assignments and redirections.
pub(super) fn command_words(text: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    for start in scan::command_starts(text) {
        let mut walk = WrapperWalk::default();
        let mut pos = start;
        while pos < text.len() {
            let at = scan::skip_space(text, pos);
            if let Some(len) = redirection_len(&text[at..]) {
                pos = scan::read_word(text, at + len).1;
                continue;
            }
            let (word_start, word_end) = scan::read_word(text, pos);
            if word_start == word_end {
                break;
            }
            pos = word_end;
            match walk.step(&text[word_start..word_end]) {
                Next::Skip => {}
                Next::Stop => break,
                Next::Command { last } => {
                    words.push((word_start, word_end));
                    if last {
                        break;
                    }
                }
            }
        }
    }
    words
}

#[derive(Default)]
struct WrapperWalk {
    wrapper: Option<String>,
    positionals: usize,
    options_done: bool,
    skip_arg: bool,
}

enum Next {
    Skip,
    Stop,
    /// A command word; `last` unless it is a wrapper whose own command follows.
    Command {
        last: bool,
    },
}

impl WrapperWalk {
    fn step(&mut self, word: &str) -> Next {
        let plain = unquote(word);
        if self.skip_arg {
            self.skip_arg = false;
            return Next::Skip;
        }
        if let Some(wrapper) = self.wrapper.as_deref().filter(|_| !self.options_done) {
            if plain == "--" {
                self.options_done = true;
                return Next::Skip;
            }
            if plain.starts_with('-') {
                return self.wrapper_option(wrapper.to_owned(), &plain);
            }
        }
        if self.positionals > 0 {
            self.positionals -= 1;
            return Next::Skip;
        }
        if is_assignment(word) {
            return Next::Skip;
        }
        let name = command_name(word);
        if !WRAPPERS.contains(&name.as_str()) {
            return Next::Command { last: true };
        }
        self.positionals = positional_args(&name);
        self.wrapper = Some(name);
        self.options_done = false;
        Next::Command { last: false }
    }

    fn wrapper_option(&mut self, wrapper: String, plain: &str) -> Next {
        let option = plain.split('=').next().unwrap_or_default();
        // env -S splits its string into one command of its own; the rest is not a new executable.
        if wrapper == "env" && (option == "--split-string" || plain.starts_with("-S")) {
            return Next::Stop;
        }
        let queries_only = non_executing_options(&wrapper).contains(&option)
            || (wrapper == "command"
                && !option.starts_with("--")
                && option[1..].contains(['v', 'V']));
        if queries_only {
            return Next::Stop;
        }
        self.skip_arg = !plain.contains('=') && options_with_arg(&wrapper).contains(&option);
        Next::Skip
    }
}

/// Whether a command word hands its quoted argument to a shell (`sh -c`, `eval`, `source`).
pub(super) fn has_shell_carrier(text: &str) -> bool {
    command_words(text)
        .into_iter()
        .any(|(s, e)| SHELL_CARRIERS.contains(&command_name(&text[s..e]).as_str()))
}

/// The command strings that `bash|sh|zsh|ksh|dash -c` would run, in order.
pub(super) fn shell_payloads(text: &str) -> Vec<String> {
    let mut payloads = Vec::new();
    for segment in top_level_segments(text) {
        for (start, end) in command_words(segment) {
            if !SHELLS.contains(&command_name(&segment[start..end]).as_str()) {
                continue;
            }
            let Some(tokens) = shlex_split(&segment[start..]) else {
                continue;
            };
            if let Some(payload) = tokens.get(1..).and_then(bash_payload) {
                payloads.push(payload.to_owned());
            }
        }
    }
    payloads
}

/// Pieces between unquoted `; & | newline` and comments.
fn top_level_segments(text: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    for step in scan::scan(
        text,
        0,
        text.len(),
        Opts {
            comments: true,
            ..Opts::default()
        },
    ) {
        let separator = step.kind == Kind::Char
            && step.quote.is_none()
            && matches!(text.as_bytes()[step.i], b';' | b'&' | b'|' | b'\n');
        if step.kind == Kind::Comment || separator {
            if start < step.i {
                segments.push(&text[start..step.i]);
            }
            start = step.j;
        }
    }
    if start < text.len() {
        segments.push(&text[start..]);
    }
    segments
}

/// The argument `-c` owns. `-o`/`-O` take the next argument even inside a bundle (`-oc`), and only
/// the documented option letters form a bundle, so `-Wc` is not `-c`.
fn bash_payload(args: &[String]) -> Option<&str> {
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token == "--" || !token.starts_with(['-', '+']) {
            break;
        }
        if BASH_OPTIONS_WITH_ARG.contains(&token.as_str()) {
            index += 2;
            continue;
        }
        let letters = &token[1..];
        if token.starts_with("--")
            || !letters
                .chars()
                .all(|c| BASH_SHORT_OPTION_LETTERS.contains(c))
        {
            index += 1;
            continue;
        }
        let takes_arg = usize::from(letters.contains(['O', 'o']));
        if letters.contains('c') {
            return args.get(index + 1 + takes_arg).map(String::as_str);
        }
        index += 1 + takes_arg;
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
enum Lex {
    Space,
    Word,
    Redirect,
    Quoted(char),
    /// After a backslash; holds the quote to return to, or `None` for a bare word.
    Escaped(Option<char>),
}

/// Python's `shlex.shlex(text, posix=True, punctuation_chars="<>")` with `whitespace_split`:
/// words split on blanks and around runs of `<`/`>`, quotes removed. `None` where shlex raises
/// (an unclosed quote, a trailing backslash).
fn shlex_split(text: &str) -> Option<Vec<String>> {
    let mut lexer = Shlex {
        tokens: Vec::new(),
        token: String::new(),
        quoted: false,
        state: Lex::Space,
    };
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if lexer.feed(c) {
            chars.next();
        }
    }
    if matches!(lexer.state, Lex::Quoted(_) | Lex::Escaped(_)) {
        return None;
    }
    lexer.emit();
    Some(lexer.tokens)
}

struct Shlex {
    tokens: Vec<String>,
    token: String,
    /// The current token had quotes, so even an empty one (`''`) is a token.
    quoted: bool,
    state: Lex,
}

impl Shlex {
    fn emit(&mut self) {
        if !self.token.is_empty() || self.quoted {
            self.tokens.push(std::mem::take(&mut self.token));
        }
        self.quoted = false;
    }

    /// Read one character; `false` leaves it to be read again in the new state.
    fn feed(&mut self, c: char) -> bool {
        match self.state {
            Lex::Quoted(q) => {
                self.quoted = true;
                if c == q {
                    self.state = Lex::Word;
                } else if c == '\\' && q == '"' {
                    self.state = Lex::Escaped(Some('"'));
                } else {
                    self.token.push(c);
                }
            }
            Lex::Escaped(back) => {
                // Inside double quotes only `\"` and `\\` are escapes; elsewhere the backslash stays.
                if back.is_some() && c != '\\' && Some(c) != back {
                    self.token.push('\\');
                }
                self.token.push(c);
                self.state = back.map_or(Lex::Word, Lex::Quoted);
            }
            _ => return self.unquoted(c),
        }
        true
    }

    fn unquoted(&mut self, c: char) -> bool {
        let redirect = c == '<' || c == '>';
        match (self.state, c) {
            (_, ' ' | '\t' | '\r' | '\n') => {
                self.emit();
                self.state = Lex::Space;
            }
            (Lex::Redirect, _) if !redirect => {
                self.emit();
                self.state = Lex::Space;
                return false;
            }
            (Lex::Word, _) if redirect => {
                self.emit();
                self.state = Lex::Space;
                return false;
            }
            (_, '\'' | '"') => self.state = Lex::Quoted(c),
            (_, '\\') => self.state = Lex::Escaped(None),
            _ => {
                self.token.push(c);
                self.state = if redirect { Lex::Redirect } else { Lex::Word };
            }
        }
        true
    }
}
