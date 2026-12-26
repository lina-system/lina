//! Bot-wall and script-shell detection: transport-level walls from status,
//! headers and body markers, and page-level verdicts from the rendering.

use crate::{
	dom::{self, Doc, Node, contains_ascii_icase},
	facts::Facts,
	strategy::header,
};

/// Statuses sites answer a user agent they refuse with (999 is `LinkedIn`'s),
/// whatever the body says: the next user agent may be served the page.
pub const BLOCKED_STATUSES: [u16; 4] = [403, 429, 503, 999];

/// A challenge interstitial carries no content (Reddit's is about 8 KB); a
/// larger page is no wall.
const CHALLENGE_PAGE_MAX_CHARS: usize = 64 * 1024;
/// A rendering longer than this is content, whatever wall wording it quotes.
const BLOCK_PAGE_MAX_CHARS: usize = 2048;
/// A rendering longer than this is content, whatever JavaScript wording it
/// quotes.
const JS_GATE_MAX_CHARS: usize = 1024;
/// A rendering this short holds no content.
pub const MIN_RENDERED_CHARS: usize = 100;
/// Inline script volume that marks a page as an application shell.
const APP_SCRIPT_BYTES: usize = 1024;

/// Wording of a page that shows nothing until JavaScript runs.
pub const JS_GATE_PHRASES: [&str; 6] = [
	"enable javascript",
	"javascript required",
	"javascript is required",
	"turn on javascript",
	"please enable javascript",
	"browser not supported",
];

/// Bot-wall wording of a block page, with the wall it names.
const BLOCK_PAGE_PHRASES: [(&str, &str); 6] = [
	("blocked by network security", "network security block"),
	("verify you are human", "human verification"),
	("are you a robot", "human verification"),
	("access to this page has been denied", "access denied page"),
	("checking your browser", "browser check"),
	("please enable js and disable any ad blocker", "DataDome"),
];

/// Mount points script-rendered applications fill in.
const APP_MOUNT_IDS: [&str; 8] =
	["root", "app", "__next", "__nuxt", "___gatsby", "svelte", "react-root", "main-app"];

/// What a fetched page turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
	/// The page has content.
	Ok,
	/// A bot protection's challenge or block page, named.
	Wall(String),
	/// An application shell that shows nothing until its scripts run.
	JsShell,
	/// The page renders to nothing.
	Empty,
}

impl Verdict {
	/// Stable name reported to callers.
	pub const fn as_str(&self) -> &'static str {
		match self {
			Self::Ok => "ok",
			Self::Wall(_) => "wall",
			Self::JsShell => "js-shell",
			Self::Empty => "empty",
		}
	}
}

/// At most `max` characters.
#[inline]
fn chars_at_most(text: &str, max: usize) -> bool {
	text.len() <= max || text.chars().nth(max).is_none()
}

/// Name the bot protection whose challenge or block page an HTML response is.
pub fn http(status: u16, headers: &[(String, String)], body: &str) -> Option<String> {
	http_with_doc(status, headers, body, None)
}

/// Same as [`http`], reusing an already-parsed DOM when available.
pub(crate) fn http_with_doc(
	status: u16,
	headers: &[(String, String)],
	body: &str,
	doc: Option<&Doc<'_>>,
) -> Option<String> {
	let content_type = header(headers, "content-type")?;
	if !contains_ascii_icase(content_type, "html") {
		return None;
	}
	if header(headers, "cf-mitigated").is_some_and(|v| v.trim().eq_ignore_ascii_case("challenge")) {
		return Some("Cloudflare".to_owned());
	}
	if !body.is_empty() && chars_at_most(body, CHALLENGE_PAGE_MAX_CHARS) {
		let challenge = if let Some(doc) = doc {
			has_challenge_form(doc)
		} else {
			// Avoid parsing HTML bodies that cannot contain an `<input>`
			// challenge field.
			let maybe = contains_ascii_icase(body, "<input")
				&& (contains_ascii_icase(body, "js_challenge")
					|| (body.contains('&') && contains_ascii_icase(body, "challenge")));
			maybe && dom::parse(body).is_ok_and(|parsed| has_challenge_form(&parsed))
		};
		if challenge {
			return Some("JavaScript challenge".to_owned());
		}
	}
	if (200..300).contains(&status) {
		return None;
	}
	let name = if body.contains("_cf_chl_opt") {
		"Cloudflare"
	} else if body.contains("captcha-delivery.com") {
		"DataDome"
	} else if body.contains("px-captcha") {
		"PerimeterX"
	} else if body.contains("blocked by network security") {
		"network security block"
	} else if body.contains("<title>Checking your browser") {
		"browser check"
	} else {
		return None;
	};
	Some(name.to_owned())
}

const LOGIN_SEGMENTS: [&str; 6] =
	["login", "log-in", "signin", "sign-in", "sign_in", "authenticate"];

/// True when `url` is a sign-in form: a site sends a reader it refuses there.
pub fn is_login_url(url: &url::Url) -> bool {
	url.path_segments().is_some_and(|mut segments| {
		segments
			.rfind(|segment| !segment.is_empty())
			.is_some_and(|segment| {
				let segment = segment.split('.').next().unwrap_or(segment);
				LOGIN_SEGMENTS
					.iter()
					.any(|login| segment.eq_ignore_ascii_case(login))
			})
	})
}

/// True when a short rendering is a wall's block page or a JavaScript gate
/// rather than content.
pub fn is_block_page(text: &str) -> bool {
	let text = text.trim();
	if !chars_at_most(text, BLOCK_PAGE_MAX_CHARS) {
		return false;
	}
	BLOCK_PAGE_PHRASES
		.iter()
		.any(|(phrase, _)| contains_ascii_icase(text, phrase))
		|| JS_GATE_PHRASES
			.iter()
			.any(|phrase| contains_ascii_icase(text, phrase))
}

/// Judge a rendered page: a wall's block page, a script shell, nothing, or
/// content.
pub fn page(doc: &Doc<'_>, facts: &Facts, rendered: &str) -> Verdict {
	if facts.text_chars + facts.script_bytes <= CHALLENGE_PAGE_MAX_CHARS && has_challenge_form(doc) {
		return Verdict::Wall("JavaScript challenge".to_owned());
	}
	let text = rendered.trim();
	if chars_at_most(text, BLOCK_PAGE_MAX_CHARS) {
		if let Some((_, name)) = BLOCK_PAGE_PHRASES
			.iter()
			.find(|(phrase, _)| contains_ascii_icase(text, phrase))
		{
			return Verdict::Wall((*name).to_owned());
		}
		if chars_at_most(text, JS_GATE_MAX_CHARS - 1)
			&& JS_GATE_PHRASES
				.iter()
				.any(|phrase| contains_ascii_icase(text, phrase))
		{
			return Verdict::JsShell;
		}
	}
	if chars_at_most(text, MIN_RENDERED_CHARS) {
		return if is_app_shell(doc, facts) || noscript_gate(doc) {
			Verdict::JsShell
		} else {
			Verdict::Empty
		};
	}
	Verdict::Ok
}

/// True when the page holds an `<input name="js_challenge">` field outside
/// `<template>`.
fn has_challenge_form(doc: &Doc<'_>) -> bool {
	let mut i = 0;
	let len = doc.len();
	while i < len {
		if let Node::Tag(tag) = doc.node(i) {
			match tag.name() {
				"template" => {
					i = tag.end();
					continue;
				},
				"input"
					if tag
						.attr("name")
						.is_some_and(|name| name.trim() == "js_challenge") =>
				{
					return true;
				},
				_ => {},
			}
		}
		i += 1;
	}
	false
}

fn noscript_gate(doc: &Doc<'_>) -> bool {
	let mut i = 0;
	let len = doc.len();
	while i < len {
		if let Node::Tag(tag) = doc.node(i)
			&& tag.name() == "noscript"
			&& doc.iter_range(tag.children()).any(|child| {
				matches!(child, Node::Text(text)
					if JS_GATE_PHRASES.iter().any(|phrase| contains_ascii_icase(text, phrase)))
			}) {
			return true;
		}
		i += 1;
	}
	false
}

fn is_app_shell(doc: &Doc<'_>, facts: &Facts) -> bool {
	facts.script_bytes >= APP_SCRIPT_BYTES
		|| doc.iter().any(|node| match node {
			Node::Tag(tag) => {
				(tag.name() == "script" && tag.has_attr("src"))
					|| tag.attr("id").is_some_and(|id| APP_MOUNT_IDS.contains(&id))
					|| tag.name() == "app-root"
			},
			Node::Text(_) => false,
		})
}

#[cfg(test)]
mod tests {
	use url::Url;

	use super::*;
	use crate::facts::collect;

	fn html(headers: &[(&str, &str)]) -> Vec<(String, String)> {
		let mut out = vec![("Content-Type".to_owned(), "text/html; charset=utf-8".to_owned())];
		out.extend(
			headers
				.iter()
				.map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
		);
		out
	}

	#[test]
	fn challenge_forms_count_only_as_fields() {
		for form in [
			"<input type=hidden name='js_challenge'>",
			"<INPUT TYPE=hidden NAME=js_challenge>",
			r#"<input type="hidden" name="js&#95;challenge">"#,
		] {
			let body = format!("<html><body><form>{form}</form></body></html>");
			assert_eq!(
				http(200, &html(&[]), &body).as_deref(),
				Some("JavaScript challenge"),
				"{form}"
			);
		}
		let quoted = r#"<article><pre>&lt;input name="js_challenge"&gt; _cf_chl_opt px-captcha</pre>
			<!-- <input name="js_challenge"> -->
			<script>const s = '</scripture><input name="js_challenge">';</script>
			<textarea><input name="js_challenge"></textarea><xmp><input name="js_challenge"></xmp>
			<template><input name="js_challenge"></template>
			<input-example name="js_challenge"></input-example><input data-name="js_challenge">
			<div data-example='<input name="js_challenge">'></div></article>"#;
		assert_eq!(http(200, &html(&[]), quoted), None);
	}

	#[test]
	fn login_urls() {
		let login = |url: &str| is_login_url(&Url::parse(url).unwrap());
		assert!(login("https://x.test/login/?reason=agent"));
		assert!(login("https://x.test/accounts/Sign-In.aspx"));
		assert!(!login("https://x.test/blog/how-login-works"));
		assert!(!login("https://x.test/"));
	}

	#[test]
	fn header_and_error_markers() {
		assert_eq!(
			http(403, &html(&[("cf-mitigated", "challenge")]), "").as_deref(),
			Some("Cloudflare")
		);
		assert_eq!(http(403, &html(&[]), "x captcha-delivery.com").as_deref(), Some("DataDome"));
		assert_eq!(http(200, &html(&[]), "x captcha-delivery.com"), None);
		assert_eq!(http(403, &[], "_cf_chl_opt"), None);
		assert_eq!(http(403, &html(&[]), "<h1>403 Forbidden</h1>"), None);
	}

	#[test]
	fn page_verdicts() {
		let url = Url::parse("https://example.test/").unwrap();
		let judge = |html: &str, rendered: &str| {
			let doc = dom::parse(html).unwrap();
			let facts = collect(&doc, &url);
			page(&doc, &facts, rendered)
		};
		assert_eq!(judge("<div id=root></div><script>start()</script>", ""), Verdict::JsShell);
		assert_eq!(judge("<p>Hi</p>", "Hi"), Verdict::Empty);
		assert_eq!(
			judge("<p>x</p>", "Please enable JavaScript to view this site."),
			Verdict::JsShell
		);
		assert_eq!(
			judge("<p>x</p>", "You've been blocked by network security."),
			Verdict::Wall("network security block".to_owned())
		);
		let long = "Readers enable javascript in settings. ".repeat(40);
		assert_eq!(judge("<p>x</p>", &long), Verdict::Ok);
		assert_eq!(
			judge(
				"<body><noscript>It is necessary to enable JavaScript.</noscript><div></div></body>",
				""
			),
			Verdict::JsShell
		);
		assert_eq!(
			judge("<p>x</p>", "Please enable JS and disable any ad blocker"),
			Verdict::Wall("DataDome".to_owned())
		);
		assert_eq!(
			judge("<p>x</p>", "Checking your browser... This should only take a few seconds."),
			Verdict::Wall("browser check".to_owned())
		);
		let check = "<html><head><title>Checking your browser...</title></head></html>";
		assert_eq!(http(403, &html(&[]), check).as_deref(), Some("browser check"));
	}
}
