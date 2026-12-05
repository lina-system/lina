//! search_files: ripgrep over a root the read rules admit. rg prints in path order and is stopped once the page and
//! one entry past it are read, so a broad search costs what it shows, and the next page continues where this one
//! stopped.

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{ChildStderr, Command};

use super::file_policy;
use super::{Entry, Needs, Sharing, Step, Tools};
use crate::redact;
use crate::sources;

/// A search that runs longer is stopped and keeps what it read.
/// A huge tree of unreadable folders would otherwise hold all of its stderr in memory.
const STDERR_BYTES: usize = 64 * 1024;
const ROW_CHARS: usize = 500;

const MACOS_NOTE: &str = " On macOS, broad searches above the user home automatically skip TCC-protected folders (Desktop, Documents, Downloads, Library, Movies, Music, Pictures); target one directly when access is intentional.";

pub fn register(tools: &mut Tools, needs: &Needs) {
    // Five sixths of the round's limit, 50 of its 60 seconds: the search stops itself first and answers with the
    // matches it has, where the round would drop them.
    let mut entry = entry(
        needs.workdir.clone(),
        needs.services.home.clone(),
        needs.services.tool_limit - needs.services.tool_limit / 6,
    );
    entry
        .description
        .push_str(&super::desk_inbox(needs.services));
    tools.register("search_files", entry);
}

/// search_files in the table: it reads beside other calls, and its result is held to the default budget.
fn entry(workdir: Option<PathBuf>, home: PathBuf, time: Duration) -> Entry {
    let scope = workdir.clone();
    let macos = if cfg!(target_os = "macos") {
        MACOS_NOTE
    } else {
        ""
    };
    Entry {
        description: format!(
            "Search file contents or find files by name. Use this instead of grep/rg/find/ls in terminal. Ripgrep-backed, faster than shell equivalents.{macos}\n\nContent search (target='content'): Regex search inside files. Output modes: full matches with line numbers, file paths only, or match counts.\n\nFile search (target='files'): Find files by glob pattern (e.g., '*.py', '*config*'). Also use this instead of ls. Results come in path order by default; exact global newest-first order is an explicit opt-in and may scan the full tree."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regex pattern for content search, or glob pattern (e.g., '*.py') for file search"},
                "target": {"type": "string", "enum": ["content", "files"], "description": "'content' searches inside file contents, 'files' searches for files by name", "default": "content"},
                "path": {"type": "string", "description": "Directory or file to search in (default: current working directory)", "default": "."},
                "file_glob": {"type": "string", "description": "Filter files by pattern in grep mode (e.g., '*.py' to only search Python files)"},
                "limit": {"type": "integer", "description": "Maximum number of results to return (default: 50)", "default": 50, "minimum": 1},
                "offset": {"type": "integer", "description": "Skip first N results for pagination (default: 0)", "default": 0, "minimum": 0},
                "order": {"type": "string", "enum": ["discovery", "modified"], "description": "File-search order: 'discovery' is path order; 'modified' is exact global newest-first and may scan the full tree; ignored for content", "default": "discovery"},
                "output_mode": {"type": "string", "enum": ["content", "files_only", "count"], "description": "Output format for grep mode: 'content' shows matching lines with line numbers, 'files_only' lists file paths, 'count' shows match counts per file", "default": "content"},
                "context": {"type": "integer", "description": "Number of context lines before and after each match (grep mode only)", "default": 0, "minimum": 0}
            },
            "required": ["pattern"]
        }),
        step: Step::ReadingAFile,
        preview: Box::new(|args| {
            redact::file_content(args["pattern"].as_str().unwrap_or_default(), false)
        }),
        sharing: Box::new(move |args| Sharing {
            paths: file_policy::resolve(root(args), scope.as_deref())
                .map(|path| fs::canonicalize(&path).unwrap_or(path))
                .into_iter()
                .collect(),
            writes: false,
        }),
        budget: Some(100_000),
        ask: Box::new(|_| None),
        body: Box::new(move |args, _, _, _| {
            let (workdir, home) = (workdir.clone(), home.clone());
            Box::pin(async move {
                let mut result = search(&args, workdir.as_deref(), &home, time)
                    .await
                    .unwrap_or_else(|refusal| refusal);
                sources::leave_result(&mut result, "search_files");
                result
            })
        }),
    }
}

/// The search root as the model wrote it; missing or blank is the working directory.
fn root(args: &Value) -> &str {
    args["path"]
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .unwrap_or(".")
}

/// One call, parsed once from its argument object.
struct Query {
    pattern: String,
    /// The root as the model wrote it.
    root: String,
    target: Target,
    offset: usize,
    limit: usize,
}

enum Target {
    Content {
        mode: Mode,
        context: usize,
        file_glob: Option<String>,
    },
    Files {
        order: Order,
    },
}

enum Mode {
    Lines,
    FilesOnly,
    Count,
}

enum Order {
    Path,
    Modified,
}

impl Query {
    fn parse(args: &Value) -> Result<Self, Value> {
        let Some(pattern) = args["pattern"].as_str() else {
            return Err(json!({"error": "search_files requires a pattern string."}));
        };
        let count = |name: &str, default: i64| {
            let n = integer(&args[name]).unwrap_or(default).max(0);
            usize::try_from(n).unwrap_or(usize::MAX)
        };
        let target = match args["target"].as_str() {
            Some("files" | "find") => Target::Files {
                order: if args["order"] == "modified" {
                    Order::Modified
                } else {
                    Order::Path
                },
            },
            _ => Target::Content {
                mode: match args["output_mode"].as_str() {
                    Some("files_only") => Mode::FilesOnly,
                    Some("count") => Mode::Count,
                    _ => Mode::Lines,
                },
                context: count("context", 0),
                file_glob: args["file_glob"]
                    .as_str()
                    .filter(|glob| !glob.is_empty())
                    .map(str::to_owned),
            },
        };
        Ok(Self {
            pattern: pattern.to_owned(),
            root: root(args).to_owned(),
            target,
            offset: count("offset", 0),
            limit: count("limit", 50).max(1),
        })
    }
}

/// A count the model gave as a number or a numeric string.
fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|n| n as i64))
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// One entry rg printed, its path relative to the root.
enum Found {
    Row {
        path: String,
        line: u64,
        context: bool,
        text: String,
    },
    Count {
        path: String,
        count: u64,
    },
    Path(String),
}

impl Found {
    fn path(&self) -> &str {
        match self {
            Found::Row { path, .. } | Found::Count { path, .. } | Found::Path(path) => path,
        }
    }

    /// What it adds to total_count.
    fn weight(&self) -> u64 {
        match self {
            Found::Count { count, .. } => *count,
            _ => 1,
        }
    }
}

/// Where rg runs and what the model sees of the paths it prints.
struct Root {
    /// rg's working directory: rg anchors `--glob` patterns there, so it is the root itself.
    dir: PathBuf,
    /// The one path rg searches, relative to `dir`.
    arg: String,
    /// The root as the model wrote it.
    written: String,
    /// A file root shows as the model wrote it.
    file: bool,
}

impl Root {
    fn of(written: &str, resolved: &Path, display: &str) -> Result<Self, Value> {
        let kind = fs::metadata(resolved).map(|metadata| metadata.file_type());
        let (dir, arg, file) = match (kind, resolved.parent(), resolved.file_name()) {
            (Ok(kind), ..) if kind.is_dir() => (resolved.to_owned(), "./".to_owned(), false),
            (Ok(kind), Some(parent), Some(name)) if kind.is_file() => (
                parent.to_owned(),
                format!("./{}", name.to_string_lossy()),
                true,
            ),
            _ => {
                return Err(json!({"error": format!(
                    "Cannot search '{display}': not a directory or a regular file."
                )}));
            }
        };
        Ok(Self {
            dir,
            arg,
            written: written.to_owned(),
            file,
        })
    }

    /// A path rg printed, as the model sees it.
    fn show(&self, rel: &str) -> String {
        let rel = rel.strip_prefix("./").unwrap_or(rel);
        if self.file {
            self.written.clone()
        } else if matches!(self.written.as_str(), "." | "./") {
            rel.to_owned()
        } else {
            Path::new(&self.written)
                .join(rel)
                .to_string_lossy()
                .into_owned()
        }
    }
}

async fn search(
    args: &Value,
    workdir: Option<&Path>,
    home: &Path,
    time: Duration,
) -> Result<Value, Value> {
    let query = Query::parse(args)?;
    let (resolved, display) = file_policy::admit(&query.root, workdir, home)?;
    let root = Root::of(&query.root, &resolved, &display)?;
    if let Target::Files {
        order: Order::Modified,
    } = query.target
    {
        modern_rg().await?;
    }
    let protected = protected(&resolved);
    let excluded: Vec<String> = protected.iter().map(|(_, rel)| rel.clone()).collect();
    let multiline =
        matches!(query.target, Target::Content { .. }) && has_regex_newline(&query.pattern);
    let mut command = Command::new("rg");
    command
        .args(rg_args(&query, &root.arg, &excluded, multiline))
        .current_dir(&root.dir);
    let bound = query.offset.saturating_add(query.limit).saturating_add(1);
    let run = run(
        command,
        |line| parse(&query.target, line),
        framing(&query.target),
        bound,
        time,
    )
    .await
    .map_err(|error| match error.kind() {
        ErrorKind::NotFound => missing_rg(),
        _ => json!({"error": format!("Search failed: {error}")}),
    })?;
    let mut warnings = diagnostics(&run, &root)?;
    if !protected.is_empty() {
        let names: Vec<&str> = protected.iter().map(|(name, _)| *name).collect();
        warnings.push(format!(
            "Skipped macOS protected folders during broad search to avoid an unattended privacy prompt: {}. Search a protected folder directly when access is intentional.",
            names.join(", ")
        ));
    }
    if multiline {
        warnings.push("Pattern contains \\n — multiline mode (-U) was enabled automatically so the regex can match across line boundaries.".into());
    }
    Ok(render(&query, &root, home, &run, warnings))
}

fn missing_rg() -> Value {
    json!({"error": "search_files needs ripgrep: no rg is on the PATH of lina-core. Install ripgrep 14 or newer."})
}

/// `--sortr=modified` is an exact newest-first order only from ripgrep 14 on.
async fn modern_rg() -> Result<(), Value> {
    let stdout = match Command::new("rg").arg("--version").output().await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing_rg()),
        output => output.map(|output| output.stdout).unwrap_or_default(),
    };
    let major = String::from_utf8_lossy(&stdout)
        .strip_prefix("ripgrep ")
        .and_then(|rest| rest.split('.').next()?.parse::<u32>().ok());
    if major.is_some_and(|major| major >= 14) {
        Ok(())
    } else {
        Err(
            json!({"error": "Exact modification-time order requires ripgrep 14 or newer; upgrade ripgrep or use order='discovery'."}),
        )
    }
}

/// A regex newline: a literal newline, or an `n` behind an odd number of backslashes (`\\n` is a backslash and n).
fn has_regex_newline(pattern: &str) -> bool {
    let mut backslashes = 0;
    for ch in pattern.chars() {
        if ch == '\n' || ch == 'n' && backslashes % 2 == 1 {
            return true;
        }
        backslashes = if ch == '\\' { backslashes + 1 } else { 0 };
    }
    false
}

/// The rg arguments of a query that searches `path`, leaving out `excluded` folders relative to the root.
fn rg_args(query: &Query, path: &str, excluded: &[String], multiline: bool) -> Vec<String> {
    let owned = |items: &[&str]| {
        items
            .iter()
            .map(|item| item.to_string())
            .collect::<Vec<_>>()
    };
    let mut args = owned(&["--no-config"]);
    // After the model's own glob: of the globs that match a path, rg obeys the last.
    let exclusions = excluded
        .iter()
        .flat_map(|rel| ["--glob".to_owned(), format!("!/{rel}")]);
    match &query.target {
        Target::Files { order } => {
            args.push("--files".into());
            // A file name may contain a newline. `--null` ends each path at a NUL, which a name cannot contain.
            args.push("--null".into());
            args.push(match order {
                Order::Path => "--sort=path".into(),
                Order::Modified => "--sortr=modified".into(),
            });
            let pattern = &query.pattern;
            let glob = if pattern.contains('/') || pattern.starts_with('*') {
                pattern.clone()
            } else {
                format!("*{pattern}")
            };
            args.extend(["-g".into(), glob]);
            args.extend(exclusions);
        }
        Target::Content {
            mode,
            context,
            file_glob,
        } => {
            args.extend(owned(&[
                "--line-number",
                "--no-heading",
                "--with-filename",
                "--sort=path",
            ]));
            match mode {
                Mode::Lines => {
                    args.extend(owned(&[
                        "--null",
                        "--max-columns",
                        "2000",
                        "--max-columns-preview",
                    ]));
                    if *context > 0 {
                        args.extend(["-C".into(), context.to_string()]);
                    }
                }
                Mode::Count => args.extend(owned(&["--null", "-c"])),
                Mode::FilesOnly => args.extend(owned(&["-l", "--null"])),
            }
            if multiline {
                args.push("--multiline".into());
            }
            if let Some(glob) = file_glob {
                args.extend(["--glob".into(), glob.clone()]);
            }
            args.extend(exclusions);
            args.extend(["-e".into(), query.pattern.clone()]);
        }
    }
    args.extend(["--".into(), path.into()]);
    args
}

/// The entry one rg record holds, if any.
fn parse(target: &Target, line: &str) -> Option<Found> {
    let relative = |path: &str| path.strip_prefix("./").unwrap_or(path).to_owned();
    match target {
        Target::Files { .. }
        | Target::Content {
            mode: Mode::FilesOnly,
            ..
        } => (!line.is_empty()).then(|| Found::Path(relative(line))),
        Target::Content {
            mode: Mode::Count, ..
        } => {
            let (path, count) = line.split_once('\0')?;
            Some(Found::Count {
                path: relative(path),
                count: count.parse().ok()?,
            })
        }
        Target::Content {
            mode: Mode::Lines, ..
        } => {
            let (path, rest) = line.split_once('\0')?;
            let (number, rest) = rest.split_at(rest.find(|ch: char| !ch.is_ascii_digit())?);
            let context = match rest.chars().next()? {
                ':' => false,
                '-' => true,
                _ => return None,
            };
            Some(Found::Row {
                path: relative(path),
                line: number.parse().ok()?,
                context,
                text: rest[1..].to_owned(),
            })
        }
    }
}

/// Where one rg record ends. A file name may contain a newline, so the path ends at the NUL `--null` writes
/// after it. Reading to the next newline cuts the name in two, and the read-policy check then sees the tail.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// Newline-ended text. The runner's own tests use this.
    Line,
    /// `--files` and a list of matching files: each path ends at a NUL.
    Nul,
    /// A content row or a count: the path ends at a NUL and the rest of the record ends at a newline.
    NulThenLine,
}

fn framing(target: &Target) -> Framing {
    match target {
        Target::Files { .. }
        | Target::Content {
            mode: Mode::FilesOnly,
            ..
        } => Framing::Nul,
        Target::Content { .. } => Framing::NulThenLine,
    }
}

/// How a run of rg ended.
#[derive(Debug)]
enum End {
    /// It ended by itself.
    Exited(ExitStatus),
    /// It was stopped once the bound was kept.
    Bound,
    /// It was stopped at its time limit.
    Timeout,
}

struct Run<T> {
    found: Vec<T>,
    stderr: String,
    end: End,
}

/// Runs `command`, keeping what `parse` finds in its output records until `bound` are kept or `limit` passes,
/// then stops it. The process ends with the run, and with its future when that is dropped.
async fn run<T>(
    mut command: Command,
    parse: impl Fn(&str) -> Option<T>,
    framing: Framing,
    bound: usize,
    limit: Duration,
) -> io::Result<Run<T>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stderr = tokio::spawn(drain(child.stderr.take().expect("stderr is piped")));
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut found = Vec::new();
    let read = async {
        while found.len() < bound {
            let Some(text) = read_record(&mut stdout, framing).await? else {
                return Ok(false);
            };
            found.extend(parse(&text));
        }
        io::Result::Ok(true)
    };
    let end = match tokio::time::timeout(limit, read).await {
        Ok(Ok(false)) => End::Exited(child.wait().await?),
        Ok(Ok(true)) => End::Bound,
        Ok(Err(error)) => return Err(error),
        Err(_) => End::Timeout,
    };
    if !matches!(end, End::Exited(_)) {
        child.kill().await?;
    }
    let stderr = stderr.await.unwrap_or_default();
    Ok(Run {
        found,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        end,
    })
}

/// One record, or the end of `stdout`. A content record is `path\0rest\n` and a file list is `path\0`, so a
/// newline inside the path stays part of the path.
async fn read_record<R: AsyncBufRead + Unpin>(
    stdout: &mut R,
    framing: Framing,
) -> io::Result<Option<String>> {
    if framing == Framing::Line {
        let mut line = Vec::new();
        if stdout.read_until(b'\n', &mut line).await? == 0 {
            return Ok(None);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
    }
    let Some(mut path) = read_path(stdout).await? else {
        return Ok(None);
    };
    if framing == Framing::NulThenLine {
        let mut rest = Vec::new();
        stdout.read_until(b'\n', &mut rest).await?;
        if rest.last() == Some(&b'\n') {
            rest.pop();
        }
        path.push(0);
        path.extend_from_slice(&rest);
    }
    Ok(Some(String::from_utf8_lossy(&path).into_owned()))
}

/// The path bytes up to the NUL `--null` writes after them. rg prints a `--` line between context groups, and
/// that line has no NUL, so it arrives in front of the next path.
async fn read_path<R: AsyncBufRead + Unpin>(stdout: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut raw = Vec::new();
    if stdout.read_until(0, &mut raw).await? == 0 {
        return Ok(None);
    }
    if raw.last() == Some(&0) {
        raw.pop();
    }
    while raw.starts_with(b"--\n") {
        raw.drain(..3);
    }
    Ok((!raw.is_empty()).then_some(raw))
}

/// Reads a pipe to its end so rg never blocks on it, keeping the first STDERR_BYTES in whole lines.
async fn drain(mut pipe: ChildStderr) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = [0; 8192];
    while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
        let room = STDERR_BYTES - kept.len();
        kept.extend_from_slice(&chunk[..read.min(room)]);
    }
    if kept.len() == STDERR_BYTES {
        kept.truncate(
            kept.iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |end| end + 1),
        );
    }
    kept
}

/// The path of an unreadable-path line, in either shape rg prints it.
fn unreadable_path(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix("rg: ")?
        .strip_suffix(": Permission denied (os error 13)")?;
    Some(
        rest.split_once(": IO error for operation on ")
            .map_or(rest, |(path, _)| path),
    )
}

/// The warnings rg's stderr gives, or the failure when rg failed without printing an entry.
fn diagnostics(run: &Run<Found>, root: &Root) -> Result<Vec<String>, Value> {
    let exited = match run.end {
        End::Exited(status) if matches!(status.code(), Some(0 | 1)) => return Ok(Vec::new()),
        End::Exited(_) => true,
        End::Bound | End::Timeout => false,
    };
    let mut unreadable: Vec<&str> = Vec::new();
    let mut other = None;
    for line in run
        .stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        match unreadable_path(line) {
            Some(path) if !unreadable.contains(&path) => unreadable.push(path),
            Some(_) => {}
            None => other = other.or(Some(line)),
        }
    }
    let mut warnings = Vec::new();
    if let Some(line) = other.filter(|_| exited) {
        if run.found.is_empty() {
            return Err(json!({"error": format!("Search failed: {}", run.stderr.trim())}));
        }
        warnings.push(format!(
            "The search reported errors for some paths; results may be incomplete ({line})."
        ));
    }
    if !unreadable.is_empty() {
        let shown: Vec<String> = unreadable
            .iter()
            .take(3)
            .map(|path| root.show(path))
            .collect();
        let more = match unreadable.len().saturating_sub(3) {
            0 => String::new(),
            more => format!(" (+{more} more)"),
        };
        warnings.push(format!(
            "Skipped {} unreadable path(s) with restricted permissions: {}{more}. Results may be incomplete; fix permissions or run as a user that can read them to include them.",
            unreadable.len(),
            shown.join(", ")
        ));
    }
    Ok(warnings)
}

/// The result object: the page of what rg printed, without the entries of files the read rules keep from the model.
fn render(
    query: &Query,
    root: &Root,
    home: &Path,
    run: &Run<Found>,
    warnings: Vec<String>,
) -> Value {
    let within = query.offset.saturating_add(query.limit);
    let total: u64 = run.found.iter().take(within).map(Found::weight).sum();
    let mut blocked: HashMap<&str, bool> = HashMap::new();
    let mut omitted = 0;
    let page = run
        .found
        .iter()
        .take(within)
        .skip(query.offset)
        .filter(|found| {
            let is_blocked = *blocked.entry(found.path()).or_insert_with(|| {
                let path = root.dir.join(found.path());
                let path = fs::canonicalize(&path).unwrap_or(path);
                file_policy::blocked(&path, home).is_some()
            });
            omitted += usize::from(is_blocked);
            !is_blocked
        });
    let mut rows: Vec<String> = Vec::new();
    let mut files = Vec::new();
    let mut counts = Map::new();
    let mut last = None;
    for found in page {
        match found {
            Found::Row {
                path,
                line,
                context,
                text,
            } => {
                if last != Some(path) {
                    rows.push(root.show(path));
                    last = Some(path);
                }
                let cut: String = text.chars().take(ROW_CHARS).collect();
                let secret = file_policy::is_secret_file(Path::new(path));
                let mark = if *context { '-' } else { ':' };
                rows.push(format!(
                    "  {line}{mark} {}",
                    redact::file_content(cut.trim_end(), secret)
                ));
            }
            Found::Count { path, count } => {
                counts.insert(root.show(path), json!(count));
            }
            Found::Path(path) => files.push(root.show(path)),
        }
    }
    let mut result = json!({"total_count": total});
    if !rows.is_empty() {
        result["matches_format"] = json!(
            "path-grouped: each file path on its own line, followed by indented '<line>: <content>' rows for matching lines and '<line>- <content>' rows for context lines"
        );
        result["matches_text"] = json!(rows.join("\n"));
    }
    if !files.is_empty() {
        result["files"] = json!(files);
    }
    if !counts.is_empty() {
        result["counts"] = Value::Object(counts);
    }
    match run.end {
        End::Bound => {
            result["truncated"] = json!(true);
            result["total_count_is_lower_bound"] = json!(true);
            result["_hint"] = json!(format!(
                "Results truncated. Use offset={within} to see more, or narrow with a more specific pattern or file_glob."
            ));
        }
        End::Timeout => {
            result["truncated"] = json!(true);
            result["total_count_is_lower_bound"] = json!(true);
            result["limit_reason"] = json!("search_timeout");
            result["_hint"] = json!(
                "The search stopped at its time limit. Narrow the path, the pattern or file_glob."
            );
        }
        End::Exited(_) => {}
    }
    if omitted > 0 {
        result["_omitted"] = json!(format!(
            "{omitted} result(s) omitted because they target credential, token, cache, or secret-bearing environment files."
        ));
    }
    if !warnings.is_empty() {
        result["warning"] = json!(warnings.join(" "));
    }
    result
}

/// The folders macOS asks the user about before a process opens them.
#[cfg(target_os = "macos")]
const PROTECTED: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    "Movies",
    "Music",
    "Pictures",
];

/// The protected folders strictly below the canonical `root`, each with its path relative to the root. A search
/// skips them unopened, so a broad search raises no privacy prompt nobody is there to answer.
#[cfg(target_os = "macos")]
fn protected(root: &Path) -> Vec<(&'static str, String)> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    let home = fs::canonicalize(&home).unwrap_or(home);
    PROTECTED
        .iter()
        .filter_map(|name| {
            let folder = home.join(name);
            let rel = folder.strip_prefix(root).ok()?;
            (!rel.as_os_str().is_empty()).then(|| (*name, rel.to_string_lossy().into_owned()))
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn protected(_root: &Path) -> Vec<(&'static str, String)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell that writes its pid to a fresh file, then becomes `program`.
    fn shell(program: &str) -> (Command, PathBuf) {
        let pidfile = std::env::temp_dir().join(format!(
            "lina-core-search-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("echo $$ > '{}'; exec {program}", pidfile.display()));
        (command, pidfile)
    }

    fn alive(pidfile: &Path) -> bool {
        let pid = fs::read_to_string(pidfile).unwrap();
        fs::remove_file(pidfile).unwrap();
        std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    #[tokio::test]
    async fn the_runner_stops_a_command_once_the_bound_is_kept() {
        let (command, pidfile) = shell("yes");

        let run = run(
            command,
            |line| Some(line.to_owned()),
            Framing::Line,
            5,
            Duration::from_secs(30),
        )
        .await
        .unwrap();

        assert!(matches!(run.end, End::Bound), "{:?}", run.end);
        assert_eq!(run.found, ["y"; 5]);
        assert!(!alive(&pidfile));
    }

    #[tokio::test]
    async fn the_runner_stops_a_silent_command_at_its_time_limit() {
        let (command, pidfile) = shell("sleep 600");

        let run = run(
            command,
            |line| Some(line.to_owned()),
            Framing::Line,
            5,
            Duration::from_millis(200),
        )
        .await
        .unwrap();

        assert!(matches!(run.end, End::Timeout), "{:?}", run.end);
        assert!(run.found.is_empty());
        assert!(!alive(&pidfile));
    }

    /// A blocked folder holds a file whose name contains a newline. The match stays out of the result, and the
    /// result says it was left out. A newline in the name used to split the path, so the check ran on the tail
    /// and the file's content came back as a match in another file.
    #[tokio::test]
    async fn a_blocked_file_whose_name_contains_a_newline_is_omitted() {
        let root = std::env::temp_dir().join(format!(
            "lina-core-search-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let vault = home.join("vault");
        fs::create_dir_all(&vault).unwrap();
        let marker = "newline-file-marker-1395";
        fs::write(vault.join("secret\nname.txt"), format!("{marker}\n")).unwrap();

        let result = search(
            &json!({"pattern": marker, "path": home}),
            None,
            &home,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let _ = fs::remove_dir_all(&root);

        let text = result.to_string();
        assert!(!text.contains(marker), "{result}");
        assert_eq!(
            result["_omitted"],
            "1 result(s) omitted because they target credential, token, cache, or secret-bearing environment files."
        );
    }
}
