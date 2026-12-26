//! Page facts gathered in one pass over the document arena: head metadata,
//! alternate representations, refresh redirects, structured data and text
//! statistics the judge and the reader decide on.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::dom::{Doc, Element, Node, contains_ascii_icase};

const DOCUMENT_EXTENSIONS: [&str; 5] = [".pdf", ".docx", ".pptx", ".xlsx", ".epub"];
const MAX_DOCUMENT_LINKS: usize = 20;
/// Most frames kept, in document order.
const MAX_FRAMES: usize = 4;

/// Kind of alternate representation a page advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlternateKind {
	/// A Markdown rendering of the page (`type` mentions `markdown`).
	Markdown,
	/// An RSS or Atom feed scoped to the page.
	Feed,
}

/// A page-specific `<link rel="alternate">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternate {
	/// What the alternate holds.
	pub kind: AlternateKind,
	/// Absolute target.
	pub href: Url,
}

/// A `Refresh` redirect from a header or `<meta http-equiv="refresh">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refresh {
	/// Seconds the page asks to wait before leaving.
	pub delay_secs: u32,
	/// Absolute target.
	pub url:        Url,
}

/// Everything the reader and the judge learn about a page without rendering it.
#[derive(Debug, Clone, Default)]
pub struct Facts {
	/// `<title>` text, else `og:title`, whitespace collapsed.
	pub title:          Option<String>,
	/// Resolved `<base href>`.
	pub base:           Option<Url>,
	/// Resolved `<link rel="canonical">`.
	pub canonical:      Option<Url>,
	/// Meta description, else Open Graph or Twitter description.
	pub description:    Option<String>,
	/// Meta author, else the first JSON-LD author name.
	pub author:         Option<String>,
	/// Publication date as written by the page.
	pub published:      Option<String>,
	/// `og:type`.
	pub og_type:        Option<String>,
	/// Page-specific Markdown and feed alternates, site-wide and comment feeds
	/// excluded. On a profile, a feed titled with its person's name counts.
	pub alternates:     Vec<Alternate>,
	/// Frames of the page's own host (deduplicated, at most 4).
	pub frames:         Vec<Url>,
	/// Meta refresh redirect to another URL.
	pub refresh:        Option<Refresh>,
	/// Parsed `application/ld+json` blocks, as written.
	pub json_ld:        Vec<Value>,
	/// Parsed application state: JSON data scripts (`__NEXT_DATA__`) and
	/// `window.__STATE__ = {…}`.
	pub state_blobs:    Vec<Value>,
	/// Linked PDF and office documents (deduplicated, at most 20).
	pub document_links: Vec<Url>,
	/// Non-whitespace characters of visible text.
	pub text_chars:     usize,
	/// The part of `text_chars` inside links.
	pub link_chars:     usize,
	/// Bytes of inline script text.
	pub script_bytes:   usize,
}

#[derive(Default)]
struct Pending<'a> {
	base:          Option<&'a str>,
	canonical:     Option<&'a str>,
	alternates:    Vec<(&'a str, &'a str, &'a str)>,
	frames:        Vec<&'a str>,
	documents:     Vec<&'a str>,
	refresh:       Option<&'a str>,
	og_title:      Option<&'a str>,
	fallback_desc: Option<&'a str>,
}

/// Deferred `<script>` candidates skipped during fast collection and parsed
/// only when a page turns out to be a JS shell or lacks metadata.
#[derive(Default)]
pub(crate) struct DeferredScripts {
	pub(crate) scripts: Vec<usize>,
	pub(crate) has_faq: bool,
}

/// Gather page facts eagerly (parses all JSON-LD and state scripts).
pub fn collect(doc: &Doc<'_>, page_url: &Url) -> Facts {
	let (mut facts, deferred) = collect_inner(doc, page_url, false);
	hydrate_scripts(doc, &mut facts, &deferred);
	facts
}

/// Gather page facts lazily: skips `serde_json` and `STATE_ASSIGNMENT` regex
/// unless a JSON-LD script is needed for `FAQPage` (in reader mode) or missing
/// `author`/`published`. Call [`hydrate_scripts`] if the verdict is `JsShell`.
pub(crate) fn collect_lazy(
	doc: &Doc<'_>,
	page_url: &Url,
	need_faq: bool,
) -> (Facts, DeferredScripts) {
	collect_inner(doc, page_url, !need_faq)
}

/// Fast single-pass scan for `<meta http-equiv="refresh">` (and `<base>`).
pub(crate) fn collect_refresh(doc: &Doc<'_>, page_url: &Url) -> Option<Refresh> {
	let mut base_href: Option<&str> = None;
	let mut refresh: Option<&str> = None;
	let len = doc.len();
	let mut i = 0;
	while i < len {
		if let Some(tag) = doc.tag(i) {
			match tag.name() {
				"script" | "style" | "template" | "noscript" | "svg" => {
					i = tag.end();
					continue;
				},
				"base" if base_href.is_none() => {
					base_href = nonempty(tag.attr("href"));
				},
				"meta"
					if refresh.is_none()
						&& tag
							.attr("http-equiv")
							.is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh")) =>
				{
					refresh = nonempty(tag.attr("content"));
				},
				_ => {},
			}
		}
		i += 1;
	}
	let base = base_href.and_then(|href| page_url.join(href).ok());
	parse_refresh(refresh?, base.as_ref().unwrap_or(page_url))
}

fn collect_inner(doc: &Doc<'_>, page_url: &Url, skip_faq: bool) -> (Facts, DeferredScripts) {
	let mut facts = Facts::default();
	let mut pending = Pending::default();
	let mut deferred = DeferredScripts::default();
	let mut links: Vec<usize> = Vec::new();
	let mut ld_indices: Vec<usize> = Vec::new();
	let len = doc.len();
	let mut i = 0;
	while i < len {
		while links.last().is_some_and(|&end| end <= i) {
			links.pop();
		}
		let tag = match doc.node(i) {
			Node::Text(text) => {
				let visible = count_nonws(text);
				facts.text_chars += visible;
				if !links.is_empty() {
					facts.link_chars += visible;
				}
				i += 1;
				continue;
			},
			Node::Tag(tag) => tag,
		};
		match tag.name() {
			"script" => {
				let mut bytes = 0usize;
				for k in tag.children() {
					if let Some(t) = doc.text(k) {
						bytes += t.len();
					}
				}
				facts.script_bytes += bytes;
				let kind = tag.attr("type").unwrap_or_default().trim();
				if kind.eq_ignore_ascii_case("application/ld+json") {
					ld_indices.push(i);
				} else if bytes > 0 {
					deferred.scripts.push(i);
				}
				i = tag.end();
				continue;
			},
			"title" => {
				if facts.title.is_none() {
					let text = text_of(doc, tag);
					facts.title = collapse(&text);
				}
				i = tag.end();
				continue;
			},
			"style" | "template" | "noscript" | "svg" => {
				i = tag.end();
				continue;
			},
			"base" => {
				if pending.base.is_none() {
					pending.base = nonempty(tag.attr("href"));
				}
			},
			"link" => link(&mut pending, tag),
			"meta" => meta(&mut facts, &mut pending, tag),
			"a" => {
				if let Some(href) = nonempty(tag.attr("href"))
					&& has_document_extension(href)
				{
					pending.documents.push(href);
				}
				links.push(tag.end());
			},
			"frame" | "iframe" => pending.frames.extend(nonempty(tag.attr("src"))),
			_ => {},
		}
		i += 1;
	}
	// Parse JSON-LD scripts only when needed for missing author/published or
	// FAQPage.
	let need_meta = facts.author.is_none() || facts.published.is_none();
	for idx in ld_indices {
		if let Some(tag) = doc.tag(idx) {
			let body = text_of(doc, tag);
			let maybe_faq = !skip_faq && contains_ascii_icase(&body, "faqpage");
			if maybe_faq {
				deferred.has_faq = true;
			}
			if maybe_faq || need_meta {
				if let Some(value) = parse_json(&body) {
					facts.json_ld.push(value);
				}
			} else {
				deferred.scripts.push(idx);
			}
		}
	}
	resolve(&mut facts, pending, page_url);
	(facts, deferred)
}

/// Parse deferred `<script>` tags (state blobs and unparsed JSON-LD) when a
/// page needs embedded extraction.
pub(crate) fn hydrate_scripts(doc: &Doc<'_>, facts: &mut Facts, deferred: &DeferredScripts) {
	if deferred.scripts.is_empty() {
		return;
	}
	for &idx in &deferred.scripts {
		let Some(tag) = doc.tag(idx) else { continue };
		let body = text_of(doc, tag);
		script(facts, tag, &body);
	}
	if facts.author.is_none() || facts.published.is_none() {
		fill_ld_meta(facts);
	}
}

#[inline]
fn count_nonws(text: &str) -> usize {
	if text.is_ascii() {
		text.bytes().filter(|b| !b.is_ascii_whitespace()).count()
	} else {
		text.chars().filter(|c| !c.is_whitespace()).count()
	}
}

/// Parse a `Refresh` header or meta refresh value (`5; url=/next`).
pub fn parse_refresh(value: &str, base: &Url) -> Option<Refresh> {
	let value = value.trim_start();
	let digits = value
		.find(|c: char| !c.is_ascii_digit())
		.unwrap_or(value.len());
	let rest = value[digits..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
	if digits == 0 && rest.len() == value.len() {
		return None;
	}
	let delay_secs = if digits == 0 {
		0
	} else {
		value[..digits].parse().unwrap_or(u32::MAX)
	};
	let mut rest = rest.trim_start();
	rest = rest.strip_prefix([';', ',']).unwrap_or(rest).trim_start();
	if rest
		.get(..3)
		.is_some_and(|key| key.eq_ignore_ascii_case("url"))
		&& let Some(target) = rest[3..].trim_start().strip_prefix('=')
	{
		rest = target.trim_start();
	}
	let target = match rest.chars().next() {
		Some(quote @ ('"' | '\'')) => {
			let inner = &rest[1..];
			inner.find(quote).map_or(inner, |end| &inner[..end])
		},
		_ => rest,
	}
	.trim();
	if target.is_empty() {
		return None;
	}
	Some(Refresh { delay_secs, url: base.join(target).ok()? })
}

fn text_of<'a>(doc: &'a Doc<'a>, tag: Element<'a>) -> Cow<'a, str> {
	if let Some(single) = doc.single_text(tag.children()) {
		return Cow::Borrowed(single);
	}
	let mut out = String::new();
	for idx in tag.children() {
		if let Some(text) = doc.text(idx) {
			out.push_str(text);
		}
	}
	Cow::Owned(out)
}

fn collapse(text: &str) -> Option<String> {
	let mut out = String::with_capacity(text.len());
	for word in text.split_whitespace() {
		if !out.is_empty() {
			out.push(' ');
		}
		out.push_str(word);
	}
	(!out.is_empty()).then_some(out)
}

#[inline]
fn nonempty(value: Option<&str>) -> Option<&str> {
	value.map(str::trim).filter(|s| !s.is_empty())
}

fn link<'a>(pending: &mut Pending<'a>, tag: Element<'a>) {
	let Some(href) = nonempty(tag.attr("href")) else {
		return;
	};
	let rel = tag.attr("rel").unwrap_or_default();
	for token in rel.split_ascii_whitespace() {
		if token.eq_ignore_ascii_case("canonical") && pending.canonical.is_none() {
			pending.canonical = Some(href);
		} else if token.eq_ignore_ascii_case("alternate") {
			pending.alternates.push((
				href,
				tag.attr("type").unwrap_or_default(),
				tag.attr("title").unwrap_or_default(),
			));
		}
	}
}

fn meta<'a>(facts: &mut Facts, pending: &mut Pending<'a>, tag: Element<'a>) {
	let Some(content) = nonempty(tag.attr("content")) else {
		return;
	};
	if tag
		.attr("http-equiv")
		.is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"))
	{
		pending.refresh.get_or_insert(content);
		return;
	}
	let Some(key) = nonempty(
		tag.attr("name")
			.or_else(|| tag.attr("property"))
			.or_else(|| tag.attr("itemprop")),
	) else {
		return;
	};
	let set = |slot: &mut Option<String>| {
		if slot.is_none() {
			*slot = collapse(content);
		}
	};
	if key.eq_ignore_ascii_case("description") {
		facts.description = collapse(content);
	} else if key.eq_ignore_ascii_case("og:description")
		|| key.eq_ignore_ascii_case("twitter:description")
	{
		pending.fallback_desc.get_or_insert(content);
	} else if key.eq_ignore_ascii_case("og:title") {
		pending.og_title.get_or_insert(content);
	} else if key.eq_ignore_ascii_case("og:type") {
		set(&mut facts.og_type);
	} else if ["author", "dc.creator", "dc:creator", "parsely-author", "sailthru.author"]
		.iter()
		.any(|k| key.eq_ignore_ascii_case(k))
		|| (key.eq_ignore_ascii_case("article:author") && !content.starts_with("http"))
	{
		set(&mut facts.author);
	} else if [
		"article:published_time",
		"og:published_time",
		"datepublished",
		"dc.date",
		"dc.date.issued",
		"pubdate",
		"publish-date",
		"parsely-pub-date",
		"sailthru.date",
	]
	.iter()
	.any(|k| key.eq_ignore_ascii_case(k))
	{
		set(&mut facts.published);
	}
}

static STATE_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(
		r"^\s*(?:(?:window|self|globalThis)\.|(?:var|let|const)\s+)?([A-Za-z_$][\w$]*)\s*=\s*\{",
	)
	.expect("state assignment regex")
});

fn script(facts: &mut Facts, tag: Element<'_>, body: &str) {
	let kind = tag.attr("type").unwrap_or_default().trim();
	let id = tag.attr("id").unwrap_or_default();
	if kind.eq_ignore_ascii_case("application/ld+json") {
		facts.json_ld.extend(parse_json(body));
	} else if kind.eq_ignore_ascii_case("application/json")
		|| id == "__NEXT_DATA__"
		|| id == "__NUXT_DATA__"
	{
		facts.state_blobs.extend(parse_json(body));
	} else if (kind.is_empty()
		|| contains_ascii_icase(kind, "javascript")
		|| kind.eq_ignore_ascii_case("module"))
		&& body.contains('{')
		&& let Some(captures) = STATE_ASSIGNMENT.captures(body)
		&& is_state_name(&captures[1])
	{
		let start = captures.get(0).map_or(0, |m| m.end() - 1);
		if let Some(Ok(value)) = serde_json::Deserializer::from_str(&body[start..])
			.into_iter::<Value>()
			.next()
		{
			facts.state_blobs.push(value);
		}
	}
}

fn is_state_name(name: &str) -> bool {
	name.starts_with("__")
		|| name.contains("Initial")
		|| name.ends_with("State")
		|| name.ends_with("Data")
}

fn parse_json(body: &str) -> Option<Value> {
	let mut text = body.trim();
	for (open, close) in [("<!--", "-->"), ("//<![CDATA[", "//]]>"), ("<![CDATA[", "]]>")] {
		if let Some(inner) = text.strip_prefix(open) {
			text = inner.strip_suffix(close).unwrap_or(inner).trim();
		}
	}
	serde_json::from_str(text).ok()
}

fn has_document_extension(href: &str) -> bool {
	let path = href.split(['?', '#']).next().unwrap_or(href);
	let path = path.as_bytes();
	DOCUMENT_EXTENSIONS.iter().any(|ext| {
		path.len() > ext.len() && path[path.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
	})
}

fn resolve(facts: &mut Facts, pending: Pending<'_>, page_url: &Url) {
	if facts.author.is_none() || facts.published.is_none() {
		fill_ld_meta(facts);
	}
	facts.base = pending.base.and_then(|href| page_url.join(href).ok());
	let base = facts.base.as_ref().unwrap_or(page_url);
	facts.canonical = pending.canonical.and_then(|href| base.join(href).ok());
	facts.refresh = pending.refresh.and_then(|value| parse_refresh(value, base));
	if facts.title.is_none() {
		facts.title = pending.og_title.and_then(collapse);
	}
	if facts.description.is_none() {
		facts.description = pending.fallback_desc.and_then(collapse);
	}

	// Alternates must describe the requested page, not a site-wide index.
	let page_path = page_url
		.path()
		.strip_suffix('/')
		.unwrap_or_else(|| page_url.path());
	let person = facts
		.author
		.as_deref()
		.filter(|_| facts.og_type.as_deref() == Some("profile"));
	for (href, kind, title) in pending.alternates {
		if is_site_wide_feed(href) {
			continue;
		}
		let Ok(target) = base.join(href) else {
			continue;
		};
		let path = target.path();
		let page_specific = path == page_path
			|| (!page_path.is_empty()
				&& path
					.strip_prefix(page_path)
					.is_some_and(|rest| rest.starts_with('/') || rest.starts_with('.')));
		// A profile's feed often lives outside its path (`/@ada`, `/rss/ada`).
		let names_person =
			target.host() == page_url.host() && person.is_some_and(|person| names(title, person));
		let kind = if page_specific && contains_ascii_icase(kind, "markdown") {
			AlternateKind::Markdown
		} else if (page_specific || names_person)
			&& !page_path.is_empty()
			&& (contains_ascii_icase(kind, "rss")
				|| contains_ascii_icase(kind, "atom")
				|| contains_ascii_icase(kind, "feed"))
		{
			AlternateKind::Feed
		} else {
			continue;
		};
		facts.alternates.push(Alternate { kind, href: target });
	}

	for href in pending.frames {
		if facts.frames.len() >= MAX_FRAMES {
			break;
		}
		if let Ok(target) = base.join(href)
			&& matches!(target.scheme(), "http" | "https")
			&& target.host() == page_url.host()
			&& target != *page_url
			&& !facts.frames.contains(&target)
		{
			facts.frames.push(target);
		}
	}

	for href in pending.documents {
		if facts.document_links.len() >= MAX_DOCUMENT_LINKS {
			break;
		}
		if let Ok(target) = base.join(href)
			&& !facts.document_links.contains(&target)
		{
			facts.document_links.push(target);
		}
	}
}

fn fill_ld_meta(facts: &mut Facts) {
	for object in facts.json_ld.iter().flat_map(ld_objects) {
		if facts.author.is_none() {
			facts.author = ld_author(object);
		}
		if facts.published.is_none() {
			facts.published = object
				.get("datePublished")
				.and_then(Value::as_str)
				.and_then(collapse);
		}
	}
}

/// Whether `title` holds `name` as whole words: `Ada rss` names Ada,
/// `Adaptations` does not.
fn names(title: &str, name: &str) -> bool {
	title.match_indices(name).any(|(at, found)| {
		!title[..at].ends_with(char::is_alphanumeric)
			&& !title[at + found.len()..].starts_with(char::is_alphanumeric)
	})
}

fn is_site_wide_feed(href: &str) -> bool {
	if href.contains("RecentChanges") || href.contains("Special:") || href.contains("action=feed") {
		return true;
	}
	let b = href.as_bytes();
	let mut i = 0;
	while let Some(pos) = memchr::memchr(b'/', &b[i..]) {
		let at = i + pos;
		let rest = &b[at + 1..];
		if let Some(after) = rest.strip_prefix(b"feed")
			&& matches!(after.first(), None | Some(b'/' | b'?'))
		{
			return true;
		}
		if rest.starts_with(b"comment/") || rest.starts_with(b"comments/") {
			return true;
		}
		i = at + 1;
	}
	false
}

fn ld_objects(value: &Value) -> Vec<&Value> {
	let roots: Vec<&Value> = match value {
		Value::Array(items) => items.iter().collect(),
		other => vec![other],
	};
	let mut out = Vec::new();
	for root in roots {
		if root.is_object() {
			out.push(root);
		}
		if let Some(Value::Array(graph)) = root.get("@graph") {
			out.extend(graph.iter().filter(|item| item.is_object()));
		}
	}
	out
}

fn ld_author(object: &Value) -> Option<String> {
	let author = object.get("author")?;
	let first = match author {
		Value::Array(items) => items.first()?,
		other => other,
	};
	match first {
		Value::String(name) => collapse(name),
		Value::Object(_) => first.get("name").and_then(Value::as_str).and_then(collapse),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::dom::parse;

	fn facts(html: &str, url: &str) -> Facts {
		collect(&parse(html).unwrap(), &Url::parse(url).unwrap())
	}

	#[test]
	fn head_metadata_resolves_against_base() {
		let f = facts(
			r#"<html><head><title> A
			title </title><base href="https://cdn.test/docs/"><link rel="canonical" href="page">
			<meta name="description" content="Desc"><meta property="og:type" content="article">
			<meta name="author" content="Ada"><meta property="article:published_time" content="2024-01-02">
			<meta http-equiv="Refresh" content="0; URL='next.html'"></head><body></body></html>"#,
			"https://example.test/docs/page",
		);
		assert_eq!(f.title.as_deref(), Some("A title"));
		assert_eq!(f.base.unwrap().as_str(), "https://cdn.test/docs/");
		assert_eq!(f.canonical.unwrap().as_str(), "https://cdn.test/docs/page");
		assert_eq!(f.description.as_deref(), Some("Desc"));
		assert_eq!(f.og_type.as_deref(), Some("article"));
		assert_eq!(f.author.as_deref(), Some("Ada"));
		assert_eq!(f.published.as_deref(), Some("2024-01-02"));
		assert_eq!(f.refresh.unwrap(), Refresh {
			delay_secs: 0,
			url:        Url::parse("https://cdn.test/docs/next.html").unwrap(),
		});
	}

	#[test]
	fn a_date_tag_that_names_no_publication_is_not_one() {
		for name in ["date", "dcterms.created"] {
			let html =
				format!(r#"<html><head><meta name="{name}" content="2024-01-02"></head></html>"#);
			assert_eq!(facts(&html, "https://example.test/a").published, None, "{name}");
		}
	}

	#[test]
	fn alternates_are_page_specific() {
		let head = r#"<link rel="alternate" type="application/rss+xml" href="/blog/rss.xml">
			<link rel="alternate" type="text/markdown" href="/llms.txt">
			<link rel="alternate" type="text/markdown" href="/guide/index.txt">
			<link rel="alternate" type="application/rss+xml" href="/guide/comments/feed.xml">
			<link rel="alternate" type="application/atom+xml" href="/guide.atom">"#;
		let f = facts(head, "https://example.test/guide/");
		let got: Vec<(AlternateKind, &str)> = f
			.alternates
			.iter()
			.map(|a| (a.kind, a.href.as_str()))
			.collect();
		assert_eq!(got, [
			(AlternateKind::Markdown, "https://example.test/guide/index.txt"),
			(AlternateKind::Feed, "https://example.test/guide.atom"),
		]);
		assert!(facts(head, "https://example.test/").alternates.is_empty());
	}

	#[test]
	fn a_profile_takes_the_feed_that_names_its_person() {
		let head = |kind: &str| {
			format!(
				r#"<meta property="og:type" content="{kind}"><meta name="author" content="Ada">
				<link rel="alternate" type="application/rss+xml" title="All posts" href="/rss/all">
				<link rel="alternate" type="application/rss+xml" title="Adaptations" href="/rss/adaptations">
				<link rel="alternate" type="text/markdown" title="Ada" href="/ada-posts.md">
				<link rel="alternate" type="application/rss+xml" title="Ada rss" href="/rss/ada">
				<link rel="alternate" type="application/rss+xml" title="Ada rss" href="https://other.test/rss/ada">"#
			)
		};
		let feeds = |kind: &str| -> Vec<String> {
			facts(&head(kind), "https://example.test/@ada")
				.alternates
				.iter()
				.map(|a| a.href.to_string())
				.collect()
		};
		assert_eq!(feeds("profile"), ["https://example.test/rss/ada"]);
		assert!(feeds("article").is_empty());

		// The name may stand only in structured data.
		let named = head("profile").replace(
			r#"<meta name="author" content="Ada">"#,
			r#"<script type="application/ld+json">{"@type":"ProfilePage","author":{"name":"Ada"}}</script>"#,
		);
		let f = facts(&named, "https://example.test/@ada");
		assert_eq!(f.alternates.len(), 1);
		assert_eq!(f.alternates[0].href.as_str(), "https://example.test/rss/ada");
	}

	#[test]
	fn text_stats_and_structured_data() {
		let f = facts(
			r#"<body><p>one two</p><a href="/files/report.PDF?dl=1">get it</a><a href="/files/report.PDF?dl=1">again</a>
			<script type="application/ld+json">{"@graph":[{"@type":"Article","author":{"name":"Grace"},"datePublished":"2023"}]}</script>
			<script id="__NEXT_DATA__" type="application/json">{"props":{}}</script>
			<script>window.__INITIAL_STATE__ = {"a":[1,2]}; boot();</script>
			<style>p{}</style></body>"#,
			"https://example.test/a",
		);
		assert_eq!(f.text_chars, "onetwogetitagain".len());
		assert_eq!(f.link_chars, "getitagain".len());
		assert_eq!(f.document_links.len(), 1);
		assert_eq!(f.document_links[0].as_str(), "https://example.test/files/report.PDF?dl=1");
		assert_eq!(f.author.as_deref(), Some("Grace"));
		assert_eq!(f.published.as_deref(), Some("2023"));
		assert_eq!(f.json_ld.len(), 1);
		assert_eq!(f.state_blobs, [
			serde_json::json!({"props": {}}),
			serde_json::json!({"a": [1, 2]})
		]);
		assert!(f.script_bytes > 0);
	}

	#[test]
	fn refresh_values() {
		let base = Url::parse("https://example.test/a/b").unwrap();
		assert_eq!(parse_refresh("5", &base), None);
		assert_eq!(parse_refresh("3;url=/c", &base).unwrap().delay_secs, 3);
		assert_eq!(
			parse_refresh("0, \"x\"", &base).unwrap().url.as_str(),
			"https://example.test/a/x"
		);
		assert_eq!(parse_refresh("nope", &base), None);
	}
}
