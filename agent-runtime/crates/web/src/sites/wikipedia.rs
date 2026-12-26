//! Wikipedia (`*.wikipedia.org/wiki/…`): the lead summary from the REST API,
//! then the article's sections from the mobile-html rendering.

use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{Md, decode_lossy, dom_elements, dom_find, dom_text},
	segment, str_of,
};
use crate::dom;

/// Registry entry.
pub const SITE: Site = Site { name: "wikipedia", open };

const SKIPPED: &[&str] = &["References", "External links", "See also", "Notes", "Further reading"];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let host = url.host_str()?;
	let lang = host.strip_suffix(".wikipedia.org")?;
	if lang.is_empty() || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
		return None;
	}
	let slug = segment(&decode_lossy(
		url.path()
			.strip_prefix("/wiki/")
			.filter(|t| !t.is_empty())?,
	));
	let summary_url = format!("https://{host}/api/rest_v1/page/summary/{slug}");
	let content_url = format!("https://{host}/api/rest_v1/page/mobile-html/{slug}");
	fetch(Fetch::get(summary_url), move |reply, _| {
		let mut md = Md::empty();
		if reply.ok() {
			let s = reply.json_value()?;
			md.fmt(format_args!("# {}\n\n", str_of(&s, "title").unwrap_or_default()));
			if let Some(d) = str_of(&s, "description") {
				md.fmt(format_args!("*{d}*\n\n"));
			}
			md.fmt(format_args!("{}\n\n---\n\n", str_of(&s, "extract").unwrap_or_default()));
		}
		fetch(Fetch::get(content_url), move |reply, _| {
			if let Some(html) = reply.body_text() {
				render_sections(&html, &mut md);
			}
			let out = md.finish();
			(!out.is_empty()).then(|| {
				Done::new(out, "wikipedia")
					.note("Fetched via Wikipedia API")
					.finish()
			})?
		})
	})
}

fn render_sections(html: &str, out: &mut Md) {
	let Ok(doc) = dom::parse(html) else { return };
	for (_, section) in dom_elements(&doc, 0..doc.len()) {
		if section.name() != "section" {
			continue;
		}
		let range = section.children();
		if let Some((_, h)) =
			dom_find(&doc, range.clone(), |t| matches!(t.name(), "h2" | "h3" | "h4"))
		{
			let text = dom_text(&doc, h.children());
			let text = text.trim();
			if SKIPPED.contains(&text) {
				continue;
			}
			if !text.is_empty() {
				let level = if h.name() == "h2" { "##" } else { "###" };
				out.fmt(format_args!("{level} {text}\n\n"));
			}
		}
		for (_, p) in dom_elements(&doc, range) {
			if p.name() != "p" {
				continue;
			}
			let text = dom_text(&doc, p.children());
			if text.trim().chars().count() > 20 {
				out.fmt(format_args!("{}\n\n", text.trim()));
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_article_reads_the_summary_and_its_sections() {
		let html = concat!(
			"<html><body>",
			"<section id=\"0\"><h2>History</h2>",
			"<p>Computers have a long and storied history of development.</p><p>Short.</p></section>",
			"<section id=\"1\"><h2>References</h2>",
			"<p>Some reference text that is definitely longer than twenty characters.</p></section>",
			"<section id=\"2\"><h3>Design</h3><p>Notes with <a href=\"/wiki/Chip\">chips</a> inside \
			 them for length.</p></section>",
			"</body></html>"
		);
		let mut requests = Vec::new();
		let done = run("https://en.wikipedia.org/wiki/Computer", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/summary/") {
				Fetched::json(&json!({ "title": "Computer", "description": "Machine for processing data", "extract": "A computer is a machine." }))
			} else {
				Fetched::text("text/html", html)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://en.wikipedia.org/api/rest_v1/page/summary/Computer",
			"https://en.wikipedia.org/api/rest_v1/page/mobile-html/Computer"
		]);
		assert_eq!(done.method, "wikipedia");
		assert_eq!(done.notes, ["Fetched via Wikipedia API"]);
		assert_eq!(
			done.markdown,
			"# Computer\n\n*Machine for processing data*\n\nA computer is a machine.\n\n---\n\n## \
			 History\n\nComputers have a long and storied history of development.\n\n### \
			 Design\n\nNotes with chips inside them for length.\n\n"
		);
	}

	#[test]
	fn a_second_language_and_a_percent_encoded_title_are_its_own() {
		let mut requests = Vec::new();
		let done = run("https://de.wikipedia.org/wiki/C%2B%2B", |request| {
			requests.push(request.url.clone());
			Fetched::status(404)
		});
		assert_eq!(done, None);
		assert_eq!(requests, [
			"https://de.wikipedia.org/api/rest_v1/page/summary/C%2B%2B",
			"https://de.wikipedia.org/api/rest_v1/page/mobile-html/C%2B%2B"
		]);

		let done = run("https://de.wikipedia.org/wiki/C%2B%2B", |request| {
			if request.url.contains("/summary/") {
				Fetched::json(&json!({ "title": "C++", "extract": "Eine Programmiersprache." }))
			} else {
				Fetched::text(
					"text/html",
					"<section><h2>Geschichte</h2><p>Eine lange Geschichte dieser Sprache.</p></section>",
				)
			}
		})
		.unwrap();
		assert_eq!(
			done.markdown,
			"# C++\n\nEine Programmiersprache.\n\n---\n\n## Geschichte\n\nEine lange Geschichte \
			 dieser Sprache.\n\n"
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://en.wikipedia.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.com/wiki/Computer", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://en.wikipedia.org/wiki/Computer", |_| Fetched::status(404)), None);
	}
}
