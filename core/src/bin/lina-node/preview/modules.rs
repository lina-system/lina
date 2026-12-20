//! A page's module scripts, carried inside the page (docs/core/preview.md). The preview runs at an opaque origin, so
//! the browser fetches a module script in CORS mode without the address's cookie and the core refuses it. The node
//! reads the page's module graph from the run's own server and puts it in the page: every module becomes a `data:`
//! URL under a key of one import map, and every import names a key. The browser then asks the core for no module.

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};
use url::{Position, Url};

/// Modules carried in one page at most; a larger graph leaves the page as it is.
const MOST_MODULES: usize = 512;
/// What a key starts with: a bare specifier no page is likely to use.
const KEY: &str = "@lina-preview";

/// One file of the run's server.
pub struct Fetched {
    pub kind: String,
    pub body: Vec<u8>,
}

/// `html`, served at `page` under `base`, with the module graph of its module scripts carried in it. `None` when the
/// page has no module script of the run's server, or when a module of it cannot be read, is not text, or takes the
/// page above `most` bytes: the page then goes as it is.
pub async fn carried<F: Future<Output = Option<Fetched>>>(
    page: &Url,
    base: &str,
    html: &str,
    most: usize,
    mut fetch: impl FnMut(Url) -> F,
) -> Option<String> {
    let tags = tags(html);
    let doc = tags
        .iter()
        .find(|t| t.name == "base")
        .and_then(|t| t.attr("href"))
        .and_then(|href| page.join(&href.value).ok())
        .unwrap_or_else(|| page.clone());
    let ours = |url: &Url| url.origin() == page.origin() && url.path().starts_with(base);
    let own_map = tags
        .iter()
        .find(|t| t.name == "script" && t.kind() == "importmap");
    let map = PageMap::read(own_map.map(|t| &html[t.text.0..t.text.1]), &doc)?;

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut graph = Graph::default();
    for tag in &tags {
        if tag.name == "link"
            && tag
                .attr("rel")
                .is_some_and(|r| r.value.eq_ignore_ascii_case("modulepreload"))
        {
            // A preload of a carried module would fail like the module, and starts loading before the import map.
            if tag
                .attr("href")
                .and_then(|h| doc.join(&h.value).ok())
                .is_some_and(|u| ours(&u))
            {
                edits.push((tag.start, tag.end, String::new()));
            }
            continue;
        }
        if tag.name != "script" || tag.kind() != "module" {
            continue;
        }
        match tag.attr("src") {
            Some(src) => {
                let Some(url) = doc.join(&src.value).ok().filter(|u| ours(u)) else {
                    continue;
                };
                let open = format!("{}{}", &html[tag.start..src.start], &html[src.end..tag.end]);
                let key = graph.want(url);
                edits.push((
                    tag.start,
                    tag.text.1,
                    format!("{open}import {};", json(&key)),
                ));
            }
            None => {
                let text = &html[tag.text.0..tag.text.1];
                let found = imports(text)?;
                let rewritten = rewrite(text, &found, &doc, &map, &ours, &mut graph, None);
                if rewritten != text {
                    edits.push((tag.text.0, tag.text.1, rewritten));
                }
            }
        }
    }
    if graph.urls.is_empty() {
        return None;
    }

    let mut carried: Map<String, Value> = Map::new();
    let mut size = html.len();
    let mut next = 0;
    while next < graph.urls.len() {
        if graph.urls.len() > MOST_MODULES {
            return None;
        }
        let url = graph.urls[next].clone();
        next += 1;
        let file = fetch(url.clone()).await?;
        let text = String::from_utf8(file.body).ok()?;
        let mime = mime(&file.kind);
        let text = if mime == "text/javascript" {
            let found = imports(&text)?;
            let path = &url[Position::BeforePath..Position::AfterQuery];
            let code = rewrite(&text, &found, &url, &map, &ours, &mut graph, Some(path));
            // The browser keeps one module per URL: naming the path keeps two files of the same text two modules.
            format!("{code}\n//# sourceURL={path}\n")
        } else {
            text
        };
        let data = format!(
            "data:{mime};charset=utf-8;base64,{}",
            STANDARD.encode(&text)
        );
        size += data.len() + 64;
        if size > most {
            return None;
        }
        carried.insert(key(&url), Value::String(data));
    }

    // The page's own map, with the carried modules added; its other entries keep what they named.
    let mut whole = map.raw;
    let imports = whole
        .entry("imports")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(imports) = imports else {
        return None;
    };
    imports.extend(carried);
    let first = tags
        .iter()
        .filter(|t| t.name == "script" && matches!(t.kind().as_str(), "module" | "importmap"))
        .map(|t| t.start)
        .min()?;
    if let Some(own) = own_map {
        edits.push((own.start, own.close, String::new()));
    }
    edits.push((
        first,
        first,
        format!(
            "<script type=\"importmap\">{}</script>",
            Value::Object(whole)
        ),
    ));

    edits.sort_by_key(|&(start, end, _)| (start, end));
    let mut out = String::with_capacity(size);
    let mut at = 0;
    for (start, end, with) in edits {
        if start < at {
            return None;
        }
        out.push_str(&html[at..start]);
        out.push_str(&with);
        at = end;
    }
    out.push_str(&html[at..]);
    (out.len() <= most).then_some(out)
}

/// The modules a page needs, each once, in the order they were first named.
#[derive(Default)]
struct Graph {
    urls: Vec<Url>,
    seen: HashSet<String>,
}

impl Graph {
    fn want(&mut self, mut url: Url) -> String {
        url.set_fragment(None);
        let key = key(&url);
        if self.seen.insert(key.clone()) {
            self.urls.push(url);
        }
        key
    }
}

fn key(url: &Url) -> String {
    format!("{KEY}{}", &url[Position::BeforePath..Position::AfterQuery])
}

fn json(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

/// The type a carried file is given: JSON and CSS modules keep theirs, everything else runs as JavaScript, as the run's
/// server meant it when the page imports it.
fn mime(kind: &str) -> &'static str {
    let kind = kind.to_ascii_lowercase();
    if kind.contains("json") {
        "application/json"
    } else if kind.starts_with("text/css") {
        "text/css"
    } else {
        "text/javascript"
    }
}

/// `text` with each import of a carried module naming its key, and `import.meta.url` naming the module's own address
/// when `path` is its path.
fn rewrite(
    text: &str,
    found: &[Found],
    referrer: &Url,
    map: &PageMap,
    ours: &impl Fn(&Url) -> bool,
    graph: &mut Graph,
    path: Option<&str>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for f in found {
        let with = match f {
            Found::Specifier { start, end, value } => {
                let Some(url) = map.resolve(value, referrer).filter(|u| ours(u)) else {
                    continue;
                };
                out.push_str(&text[at..*start]);
                at = *end;
                json(&graph.want(url))
            }
            Found::MetaUrl { start, end } => {
                let Some(path) = path else {
                    continue;
                };
                out.push_str(&text[at..*start]);
                at = *end;
                format!("(new URL({}, location.href).href)", json(path))
            }
        };
        out.push_str(&with);
    }
    out.push_str(&text[at..]);
    out
}

/// The page's own import map: what it says, and its `imports` to resolve specifiers with. Scopes are kept, not used.
struct PageMap {
    raw: Map<String, Value>,
    imports: Vec<(String, String)>,
}

impl PageMap {
    /// `None` for a map that is not a JSON object: the page is left as it is.
    fn read(text: Option<&str>, doc: &Url) -> Option<Self> {
        let Some(text) = text else {
            return Some(Self {
                raw: Map::new(),
                imports: Vec::new(),
            });
        };
        let Value::Object(raw) = serde_json::from_str::<Value>(text).ok()? else {
            return None;
        };
        let imports = raw
            .get("imports")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| {
                let target = doc.join(v.as_str()?).ok()?;
                Some((normalized(k, doc)?, target.to_string()))
            })
            .collect();
        Some(Self { raw, imports })
    }

    /// The URL `specifier` names from `referrer`, through the page's imports; `None` for an unmapped bare one.
    fn resolve(&self, specifier: &str, referrer: &Url) -> Option<Url> {
        let normalized = normalized(specifier, referrer)?;
        let mapped = self
            .imports
            .iter()
            .filter(|(k, _)| {
                *k == normalized || (k.ends_with('/') && normalized.starts_with(k.as_str()))
            })
            .max_by_key(|(k, _)| k.len());
        match mapped {
            Some((k, target)) => Url::parse(&format!("{target}{}", &normalized[k.len()..])).ok(),
            None => Url::parse(&normalized).ok(),
        }
    }
}

/// A specifier as an import map matches it: a URL-like one as the URL it names, a bare one as it is.
fn normalized(specifier: &str, referrer: &Url) -> Option<String> {
    if ["/", "./", "../"].iter().any(|p| specifier.starts_with(p)) {
        return Some(referrer.join(specifier).ok()?.to_string());
    }
    Some(Url::parse(specifier).map_or_else(|_| specifier.to_owned(), String::from))
}

/// A tag of the page, with its attributes and, for a script, the text inside it.
struct Tag {
    name: String,
    start: usize,
    end: usize,
    attrs: Vec<Attr>,
    /// The text of a script up to its closing tag; empty for any other tag.
    text: (usize, usize),
    /// After the closing tag of a script.
    close: usize,
}

struct Attr {
    name: String,
    value: String,
    start: usize,
    end: usize,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }

    fn kind(&self) -> String {
        self.attr("type")
            .map(|a| a.value.trim().to_ascii_lowercase())
            .unwrap_or_default()
    }
}

/// The start tags of `html`, skipping comments and the text of scripts and other raw-text elements.
fn tags(html: &str) -> Vec<Tag> {
    let lower = html.to_ascii_lowercase();
    let (s, n) = (html.as_bytes(), html.len());
    let mut found = Vec::new();
    let mut i = 0;
    while let Some(off) = lower[i..].find('<') {
        let start = i + off;
        if lower[start..].starts_with("<!--") {
            i = lower[start + 4..]
                .find("-->")
                .map_or(n, |e| start + 4 + e + 3);
            continue;
        }
        if !s.get(start + 1).is_some_and(u8::is_ascii_alphabetic) {
            i = start + 1;
            continue;
        }
        let mut j = start + 1;
        while j < n && (s[j].is_ascii_alphanumeric() || s[j] == b'-') {
            j += 1;
        }
        let name = lower[start + 1..j].to_owned();
        let mut attrs = Vec::new();
        let end = loop {
            while j < n && (s[j].is_ascii_whitespace() || s[j] == b'/') {
                j += 1;
            }
            if j >= n {
                return found;
            }
            if s[j] == b'>' {
                break j + 1;
            }
            let a = j;
            while j < n && !s[j].is_ascii_whitespace() && !matches!(s[j], b'=' | b'>' | b'/') {
                j += 1;
            }
            let attr = lower[a..j].to_owned();
            let mut k = j;
            while k < n && s[k].is_ascii_whitespace() {
                k += 1;
            }
            let mut value = String::new();
            if k < n && s[k] == b'=' {
                k += 1;
                while k < n && s[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < n && matches!(s[k], b'"' | b'\'') {
                    let q = s[k];
                    let close = html[k + 1..]
                        .bytes()
                        .position(|b| b == q)
                        .map_or(n, |p| k + 1 + p);
                    value = html[k + 1..close].to_owned();
                    j = (close + 1).min(n);
                } else {
                    let v = k;
                    while k < n && !s[k].is_ascii_whitespace() && s[k] != b'>' {
                        k += 1;
                    }
                    value = html[v..k].to_owned();
                    j = k;
                }
            }
            attrs.push(Attr {
                name: attr,
                value: value.replace("&amp;", "&"),
                start: a,
                end: j,
            });
        };
        let raw = matches!(
            name.as_str(),
            "script" | "style" | "textarea" | "title" | "xmp" | "noscript"
        );
        let (text, close) = if raw {
            let closing = format!("</{name}");
            let text_end = lower[end..].find(&closing).map_or(n, |p| end + p);
            let close = lower[text_end..].find('>').map_or(n, |p| text_end + p + 1);
            ((end, text_end), close)
        } else {
            ((end, end), end)
        };
        i = close;
        found.push(Tag {
            name,
            start,
            end,
            attrs,
            text,
            close,
        });
    }
    found
}

/// What a module's text names, by byte range: a specifier with its quotes, or an `import.meta.url`.
#[derive(Debug, PartialEq)]
enum Found {
    Specifier {
        start: usize,
        end: usize,
        value: String,
    },
    MetaUrl {
        start: usize,
        end: usize,
    },
}

/// Words after which a `/` starts a regular expression, not a division.
const BEFORE_EXPRESSION: [&str; 14] = [
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
];

/// The static and literal dynamic imports, `export ... from`, and `import.meta.url` of a module's text. `None` when
/// a string, comment, template or regular expression does not end, so the text is not read as code.
fn imports(text: &str) -> Option<Vec<Found>> {
    let mut lex = Lexer {
        s: text.as_bytes(),
        text,
        i: 0,
        found: Vec::new(),
        templates: Vec::new(),
        depth: 0,
    };
    if text.starts_with("#!") {
        lex.i = text.find('\n').unwrap_or(text.len());
    }
    lex.code()?;
    Some(lex.found)
}

struct Lexer<'a> {
    s: &'a [u8],
    text: &'a str,
    i: usize,
    found: Vec<Found>,
    /// The brace depth at each open `${` of a template.
    templates: Vec<usize>,
    depth: usize,
}

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

impl Lexer<'_> {
    fn code(&mut self) -> Option<()> {
        let mut regex = true;
        let mut after_dot = false;
        // Whether the last token was `if`, `while`, `for` (or `for await`) or `with`, and for each open `(` whether it
        // follows one: a `/` after the `)` that closes such a condition starts a regular expression, not a division.
        let mut control = false;
        let mut parens: Vec<bool> = Vec::new();
        loop {
            self.i = self.skip(self.i)?;
            let Some(&c) = self.s.get(self.i) else {
                return self.templates.is_empty().then_some(());
            };
            let dot = c == b'.'
                && self.s.get(self.i.wrapping_sub(1)) != Some(&b'.')
                && self.s.get(self.i + 1) != Some(&b'.');
            let mut opens_condition = false;
            match c {
                b'\'' | b'"' => {
                    self.i = self.string(self.i)?;
                    regex = false;
                }
                b'`' => {
                    self.i += 1;
                    self.template()?;
                    regex = false;
                }
                b'/' if regex => {
                    self.i = self.regex(self.i)?;
                    regex = false;
                }
                b'{' => {
                    self.depth += 1;
                    self.i += 1;
                    regex = true;
                }
                b'}' if self.templates.last() == Some(&self.depth) => {
                    self.templates.pop();
                    self.i += 1;
                    self.template()?;
                    regex = false;
                }
                b'}' => {
                    self.depth = self.depth.saturating_sub(1);
                    self.i += 1;
                    regex = false;
                }
                c if c.is_ascii_digit() => {
                    while self.s.get(self.i).is_some_and(|&b| ident(b) || b == b'.') {
                        self.i += 1;
                    }
                    regex = false;
                }
                c if ident(c) => {
                    let (text, start) = (self.text, self.i);
                    while self.s.get(self.i).is_some_and(|&b| ident(b)) {
                        self.i += 1;
                    }
                    let word = &text[start..self.i];
                    if !after_dot {
                        match word {
                            "import" => self.import(start)?,
                            "export" => {
                                let at = self.skip(self.i)?;
                                if matches!(self.s.get(at), Some(b'*' | b'{')) {
                                    self.clause_source(at)?;
                                }
                            }
                            _ => {}
                        }
                    }
                    regex = BEFORE_EXPRESSION.contains(&word);
                    opens_condition = !after_dot
                        && (matches!(word, "if" | "while" | "for" | "with")
                            || (control && word == "await"));
                }
                b'(' => {
                    parens.push(control);
                    self.i += 1;
                    regex = true;
                }
                b')' => {
                    self.i += 1;
                    regex = parens.pop().unwrap_or(false);
                }
                // `++` and `--` keep what came before them: after an operand they end the expression, so a `/` that
                // follows divides; before an operand, a regular expression may still follow.
                b'+' | b'-' if self.s.get(self.i + 1) == Some(&c) => self.i += 2,
                c => {
                    self.i += 1;
                    regex = !matches!(c, b')' | b']');
                }
            }
            after_dot = dot;
            control = opens_condition;
        }
    }

    /// After the word `import` at `start`: a dynamic import of a string, `import.meta.url`, or a static import.
    fn import(&mut self, start: usize) -> Option<()> {
        let at = self.skip(self.i)?;
        match self.s.get(at) {
            Some(b'(') => {
                let lit = self.skip(at + 1)?;
                if matches!(self.s.get(lit), Some(b'\'' | b'"')) {
                    let end = self.string(lit)?;
                    if matches!(self.s.get(self.skip(end)?), Some(b')' | b',')) {
                        self.specifier(lit, end);
                    }
                }
            }
            Some(b'.') => {
                let meta = self.skip(at + 1)?;
                if self.word_at(meta, "meta") {
                    let dot = self.skip(meta + 4)?;
                    if self.s.get(dot) == Some(&b'.') {
                        let url = self.skip(dot + 1)?;
                        if self.word_at(url, "url") {
                            self.found.push(Found::MetaUrl {
                                start,
                                end: url + 3,
                            });
                        }
                    }
                }
            }
            Some(b'\'' | b'"') => {
                let end = self.string(at)?;
                self.specifier(at, end);
            }
            Some(_) => self.clause_source(at)?,
            None => {}
        }
        Some(())
    }

    /// The `from "..."` that ends an import or export clause starting at `at`, if it has one.
    fn clause_source(&mut self, mut at: usize) -> Option<()> {
        for _ in 0..256 {
            at = self.skip(at)?;
            match self.s.get(at) {
                Some(b'{') => {
                    // Names inside braces, strings among them; never a nested brace.
                    at += 1;
                    loop {
                        at = self.skip(at)?;
                        match self.s.get(at)? {
                            b'}' => break,
                            b'\'' | b'"' => at = self.string(at)?,
                            b'{' => return Some(()),
                            _ => at += 1,
                        }
                    }
                    at += 1;
                }
                Some(b'*' | b',') => at += 1,
                Some(&b) if ident(b) => {
                    let start = at;
                    while self.s.get(at).is_some_and(|&b| ident(b)) {
                        at += 1;
                    }
                    if &self.text[start..at] == "from" {
                        let lit = self.skip(at)?;
                        if matches!(self.s.get(lit), Some(b'\'' | b'"')) {
                            let end = self.string(lit)?;
                            self.specifier(lit, end);
                        }
                        return Some(());
                    }
                }
                _ => return Some(()),
            }
        }
        Some(())
    }

    fn word_at(&self, at: usize, word: &str) -> bool {
        self.text[at..].starts_with(word) && !self.s.get(at + word.len()).is_some_and(|&b| ident(b))
    }

    /// Records the string literal at `start..end` as a specifier unless it holds an escape.
    fn specifier(&mut self, start: usize, end: usize) {
        let value = &self.text[start + 1..end - 1];
        if !value.contains('\\') {
            self.found.push(Found::Specifier {
                start,
                end,
                value: value.to_owned(),
            });
        }
    }

    /// Past whitespace and comments from `at`; `None` inside a comment that does not end.
    fn skip(&self, mut at: usize) -> Option<usize> {
        loop {
            match (self.s.get(at), self.s.get(at + 1)) {
                (Some(b), _) if b.is_ascii_whitespace() => at += 1,
                (Some(b'/'), Some(b'/')) => {
                    at = self.text[at..].find('\n').map_or(self.s.len(), |p| at + p);
                }
                (Some(b'/'), Some(b'*')) => {
                    at = at + 2 + self.text[at + 2..].find("*/")? + 2;
                }
                _ => return Some(at),
            }
        }
    }

    /// After the string literal starting at `at`.
    fn string(&self, at: usize) -> Option<usize> {
        let q = self.s[at];
        let mut j = at + 1;
        loop {
            match *self.s.get(j)? {
                b'\\' => j += 2,
                b'\n' => return None,
                b if b == q => return Some(j + 1),
                _ => j += 1,
            }
        }
    }

    /// After the regular expression starting at `at`, flags included.
    fn regex(&self, at: usize) -> Option<usize> {
        let mut j = at + 1;
        let mut class = false;
        loop {
            match *self.s.get(j)? {
                b'\\' => j += 2,
                b'\n' => return None,
                b'[' => {
                    class = true;
                    j += 1;
                }
                b']' => {
                    class = false;
                    j += 1;
                }
                b'/' if !class => {
                    j += 1;
                    while self.s.get(j).is_some_and(|&b| ident(b)) {
                        j += 1;
                    }
                    return Some(j);
                }
                _ => j += 1,
            }
        }
    }

    /// Through a template's text from `self.i`, to its end or into a `${` expression.
    fn template(&mut self) -> Option<()> {
        loop {
            match *self.s.get(self.i)? {
                b'\\' => self.i += 2,
                b'`' => {
                    self.i += 1;
                    return Some(());
                }
                b'$' if self.s.get(self.i + 1) == Some(&b'{') => {
                    self.i += 2;
                    self.templates.push(self.depth);
                    return Some(());
                }
                _ => self.i += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const BASE: &str = "/preview/0b7c6a2e-0000-4000-8000-000000000001/";

    fn page(path: &str) -> Url {
        Url::parse(&format!("http://127.0.0.1:4000{BASE}{path}")).unwrap()
    }

    /// The representative multi-file app of lina#601: one page wired by relative paths, one by paths under the base,
    /// an entry module, a nested import, and state both importers must share.
    fn site() -> HashMap<String, (&'static str, String)> {
        let files = [
            (
                "",
                "text/html",
                "<!doctype html><title>relative app</title>\n<p id=\"status\">modules not loaded</p>\n<input id=\"name\">\n<button id=\"greet\">greet</button>\n<p id=\"out\">no greeting yet</p>\n<script type=\"module\" src=\"./app/main.js\"></script>",
            ),
            (
                "app/main.js",
                "text/javascript",
                "import { greet } from './greet.js';\nimport { state } from './state.js';\ndocument.getElementById('status').textContent = 'relative modules loaded';\ndocument.getElementById('greet').addEventListener('click', () => {\n  state.count += 1;\n  document.getElementById('out').textContent = greet(document.getElementById('name').value) + ' #' + state.count;\n});",
            ),
            (
                "app/greet.js",
                "text/javascript",
                "import { state } from './state.js';\nexport function greet(name) { return 'hello ' + (name || 'nobody') + (state.count > 1 ? ' again' : ''); }",
            ),
            (
                "app/state.js",
                "text/javascript",
                "export const state = { count: 0 };",
            ),
            (
                "abs.html",
                "text/html",
                "<!doctype html><title>absolute app</title>\n<p id=\"status\">modules not loaded</p>\n<script type=\"module\" src=\"BASEabs/main.js\"></script>",
            ),
            (
                "abs/main.js",
                "text/javascript",
                "import { greet } from 'BASEabs/greet.js';\nimport { state } from 'BASEabs/state.js';\nexport const at = import.meta.url;",
            ),
            (
                "abs/greet.js",
                "text/javascript",
                "import { state } from 'BASEabs/state.js';\nexport function greet(name) { return 'hello ' + name; }",
            ),
            (
                "abs/state.js",
                "text/javascript",
                "export const state = { count: 0 };",
            ),
        ];
        files
            .into_iter()
            .map(|(path, kind, body)| (format!("{BASE}{path}"), (kind, body.replace("BASE", BASE))))
            .collect()
    }

    fn served(site: &HashMap<String, (&'static str, String)>, url: &Url) -> Option<Fetched> {
        let (kind, body) = site.get(url.path())?;
        Some(Fetched {
            kind: (*kind).to_owned(),
            body: body.clone().into_bytes(),
        })
    }

    async fn carry(
        path: &str,
        site: &HashMap<String, (&'static str, String)>,
    ) -> (Option<String>, Vec<String>) {
        let mut asked = Vec::new();
        let html = &site[&format!("{BASE}{path}")].1;
        let out = carried(&page(path), BASE, html, 8 << 20, |url: Url| {
            asked.push(url.path().to_owned());
            std::future::ready(served(site, &url))
        })
        .await;
        (out, asked)
    }

    /// The carried modules of a page by key, decoded; the page's own entries name no `data:` URL and are left out.
    fn modules(html: &str) -> HashMap<String, String> {
        let start =
            html.find("<script type=\"importmap\">").unwrap() + "<script type=\"importmap\">".len();
        let end = start + html[start..].find("</script>").unwrap();
        let map: Value = serde_json::from_str(&html[start..end]).unwrap();
        map["imports"]
            .as_object()
            .unwrap()
            .iter()
            .filter_map(|(k, v)| {
                let b64 = v.as_str()?.strip_prefix("data:")?.split_once(";base64,")?.1;
                Some((
                    k.clone(),
                    String::from_utf8(STANDARD.decode(b64).unwrap()).unwrap(),
                ))
            })
            .collect()
    }

    fn keys_named(text: &str) -> Vec<String> {
        imports(text)
            .unwrap()
            .into_iter()
            .filter_map(|f| match f {
                Found::Specifier { value, .. } => Some(value),
                Found::MetaUrl { .. } => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn every_module_of_both_pages_is_carried_once_and_every_import_names_a_carried_key() {
        let site = site();
        for (path, entry) in [("", "app/main.js"), ("abs.html", "abs/main.js")] {
            let (out, asked) = carry(path, &site).await;
            let out = out.unwrap_or_else(|| panic!("{path} was not carried"));
            let dir = entry.split_once('/').unwrap().0;
            let mut want: Vec<String> = ["main", "greet", "state"]
                .iter()
                .map(|m| format!("{BASE}{dir}/{m}.js"))
                .collect();
            let mut got = asked.clone();
            want.sort();
            got.sort();
            assert_eq!(got, want, "{path}: each module read from the run once");
            let carried = modules(&out);
            assert_eq!(carried.len(), 3, "{path}");
            for (key, text) in &carried {
                let file = key.strip_prefix(KEY).unwrap();
                assert!(site.contains_key(file), "{key}");
                for named in keys_named(text) {
                    assert!(
                        carried.contains_key(&named),
                        "{key} imports {named}, which is not carried"
                    );
                }
            }
            let state = format!("{KEY}{BASE}{dir}/state.js");
            let main = &carried[&format!("{KEY}{BASE}{dir}/main.js")];
            let greet = &carried[&format!("{KEY}{BASE}{dir}/greet.js")];
            assert!(
                keys_named(main).contains(&state) && keys_named(greet).contains(&state),
                "one shared state"
            );
            // The page asks the core for no module: its only module script imports the entry's key.
            assert!(!out.contains(" src="), "{out}");
            assert!(out.contains(&format!("import {};", json(&format!("{KEY}{BASE}{entry}")))));
            assert!(out.find("type=\"importmap\"").unwrap() < out.find("type=\"module\"").unwrap());
            for kept in ["<p id=\"status\">modules not loaded</p>", "</script>"] {
                assert!(out.contains(kept), "{path}: {kept}");
            }
        }
    }

    #[tokio::test]
    async fn a_module_keeps_its_own_address_in_import_meta_url() {
        let (out, _) = carry("abs.html", &site()).await;
        let carried = modules(&out.unwrap());
        let main = &carried[&format!("{KEY}{BASE}abs/main.js")];
        assert!(
            main.contains(&format!(
                "(new URL({}, location.href).href)",
                json(&format!("{BASE}abs/main.js"))
            )),
            "{main}"
        );
        assert!(!main.contains("import.meta"));
    }

    #[tokio::test]
    async fn a_page_without_a_module_of_the_run_is_left_as_it_is() {
        let mut site = site();
        let index = BASE.to_owned();
        for html in [
            "<p>hello preview</p>",
            "<script src=\"app.js\"></script><script>let a = 1;</script>",
            "<script type=\"module\" src=\"https://cdn.example/x.js\"></script>",
            "<!-- <script type=\"module\" src=\"./app/main.js\"></script> -->",
        ] {
            site.insert(index.clone(), ("text/html", html.to_owned()));
            let (out, asked) = carry("", &site).await;
            assert_eq!(out, None, "{html}");
            assert!(asked.is_empty(), "{html}");
        }
    }

    #[tokio::test]
    async fn a_module_the_run_does_not_serve_leaves_the_page_as_it_is() {
        let mut site = site();
        site.remove(&format!("{BASE}app/state.js"));
        assert_eq!(carry("", &site).await.0, None);
        let mut site = self::site();
        site.insert(
            format!("{BASE}app/greet.js"),
            ("text/javascript", "let s = 'never ends".to_owned()),
        );
        assert_eq!(
            carry("", &site).await.0,
            None,
            "a module that is not read as code"
        );
    }

    #[tokio::test]
    async fn two_files_of_the_same_text_stay_two_modules() {
        let mut site = site();
        let state = "export const state = { count: 0 };".to_owned();
        site.insert(format!("{BASE}app/copy.js"), ("text/javascript", state));
        site.insert(
            format!("{BASE}app/main.js"),
            (
                "text/javascript",
                "import { state } from './state.js';\nimport { state as copy } from './copy.js';"
                    .to_owned(),
            ),
        );
        let carried = modules(&carry("", &site).await.0.unwrap());
        let of = |m: &str| &carried[&format!("{KEY}{BASE}app/{m}.js")];
        assert_ne!(of("state"), of("copy"));
    }

    #[tokio::test]
    async fn a_page_above_the_limit_is_left_as_it_is() {
        let site = site();
        let html = &site[BASE].1;
        let out = carried(&page(""), BASE, html, html.len() + 10, |url: Url| {
            std::future::ready(served(&site, &url))
        })
        .await;
        assert_eq!(out, None);
    }

    #[tokio::test]
    async fn an_inline_module_and_the_page_s_own_import_map_are_carried_with_it() {
        let mut site = site();
        site.insert(
            BASE.to_owned(),
            (
                "text/html",
                "<head><link rel=\"modulepreload\" href=\"./app/main.js\"><script type=\"importmap\">{\"imports\": {\"greeter\": \"./app/greet.js\", \"lit\": \"https://cdn.example/lit.js\"}}</script></head>\n<script type=\"module\">import { greet } from 'greeter';\nimport { html } from 'lit';\nimport './app/main.js';</script>".to_owned(),
            ),
        );
        let (out, asked) = carry("", &site).await;
        let out = out.unwrap();
        assert!(!out.contains("modulepreload"), "{out}");
        assert_eq!(out.matches("type=\"importmap\"").count(), 1, "{out}");
        assert_eq!(asked.len(), 3, "{asked:?}");
        let carried = modules(&out);
        assert!(carried.contains_key(&format!("{KEY}{BASE}app/greet.js")));
        let map_start = out.find("{\"imports\"").unwrap();
        let map: Value = serde_json::from_str(
            &out[map_start..map_start + out[map_start..].find("</script>").unwrap()],
        )
        .unwrap();
        assert_eq!(
            map["imports"]["lit"], "https://cdn.example/lit.js",
            "the page's other entries stay"
        );
        let script = &out[out.find("<script type=\"module\">").unwrap()..];
        assert!(
            script.contains(&json(&format!("{KEY}{BASE}app/greet.js"))),
            "{script}"
        );
        assert!(script.contains("from 'lit'"), "{script}");
    }

    #[test]
    fn a_slash_after_a_postfix_increment_or_decrement_divides() {
        for text in [
            "let n = 0;\nexport const half = n++ / 2;\nimport './after.js';",
            "let a = 4, b = 2;\nexport const q = a-- / b;\nimport './after.js';",
            "let i = 1, j = [2];\ni++ / 2 / 1; j[0]-- /2/ 1;\nimport './after.js';",
        ] {
            assert_eq!(keys_named(text), ["./after.js"], "{text}");
        }
        // Before an operand, a regular expression still follows: its quote must not start a string.
        let text = "let r = ++/'/.lastIndex, s = 1 - --/'/.lastIndex;\nimport './after.js';";
        assert_eq!(keys_named(text), ["./after.js"], "{text}");
    }

    #[test]
    fn a_slash_after_a_condition_starts_a_regular_expression_and_after_other_parentheses_divides() {
        for text in [
            "if (ready) /'/.test(value);\nimport './after.js';",
            "if ((a + b) / 2 > 0) /'/.test(v);\nimport './after.js';",
            "while (more()) /'/.test(v);\nimport './after.js';",
            "for (const k of ks) /'/.test(k);\nimport './after.js';",
            "for await (const k of ks) /'/.test(k);\nimport './after.js';",
            "const c = (a + b) / 2 + '/'.length;\nimport './after.js';",
            "const d = foo(x) / 2 + '/'.length;\nimport './after.js';",
            "const e = obj.if(x) / 2 + '/'.length, f = obj.while(x) / 2 + '/'.length;\nimport './after.js';",
        ] {
            assert_eq!(keys_named(text), ["./after.js"], "{text}");
        }
    }

    #[test]
    fn only_real_imports_are_read_from_a_module() {
        let text = r#"#!/usr/bin/env node
import a, { b as c, "d e" as f } from "./one.js";
import * as all from './two.js';
import './three.css';
export { x } from "./four.js";
export * from './five.js';
export const g = 1;
export { g as h };
const lazy = () => import('./six.js');
const dyn = import(name);
const s = "import x from './no-string.js'";
const t = `import y from './no-template.js' ${ { a: `import('./no-nested.js')` }.a } import('./no-tail.js')`;
// import z from './no-line-comment.js';
/* import w from './no-block-comment.js'; */
const r = /import v from '.\/no-regex.js'/g, d = 4 / 2 / 1;
obj.import('./no-method.js');
const at = import.meta.url, env = import.meta.env;
"#;
        assert_eq!(
            keys_named(text),
            [
                "./one.js",
                "./two.js",
                "./three.css",
                "./four.js",
                "./five.js",
                "./six.js"
            ]
        );
        let metas = imports(text)
            .unwrap()
            .into_iter()
            .filter(|f| matches!(f, Found::MetaUrl { .. }))
            .count();
        assert_eq!(metas, 1);
        for unended in ["let a = 'x", "/* a", "let t = `a ${ b", "let r = (/ab"] {
            assert_eq!(imports(unended), None, "{unended}");
        }
    }
}
