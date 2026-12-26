//! IACR ePrint Archive (`eprint.iacr.org/<year>/<number>`): title, authors,
//! date, keywords and abstract from the paper page. `.pdf` URLs are declined so
//! the reader's own PDF path reads the paper: the TS handler converted the PDF
//! with a binary tool, which a sans-I/O handler cannot do.

use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch,
	helpers::{Md, dom_elements, dom_find, dom_find_all, dom_has_class, dom_text, is_digits},
};
use crate::dom::{self, Doc};

pub const SITE: Site = Site { name: "iacr", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "eprint.iacr.org" {
		return None;
	}
	let path = url.path();
	if std::path::Path::new(path)
		.extension()
		.is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
	{
		return None;
	}
	let (year, num) = path.match_indices('/').find_map(|(i, _)| {
		let (y, n) = path.get(i + 1..)?.split_once('/')?;
		(y.len() == 4 && is_digits(y) && is_digits(n)).then_some((y, n))
	})?;
	let paper_id = format!("{year}/{num}");
	fetch(Fetch::get(format!("https://eprint.iacr.org/{paper_id}")), move |reply, _| {
		let html = reply.body_text()?;
		let doc = dom::parse(&html).ok()?;
		let all = 0..doc.len();
		let title = dom_find(&doc, all.clone(), |el| el.name() == "h3" && dom_has_class(el, "mb-3"))
			.map(|(_, el)| dom_text(&doc, el.children()).trim().to_owned())
			.filter(|s| !s.is_empty())
			.or_else(|| meta(&doc, "citation_title"))
			.unwrap_or_else(|| "IACR ePrint Paper".to_owned());
		let authors: Vec<_> = dom_find_all(&doc, all.clone(), |el| {
			el.name() == "meta" && el.attr("name") == Some("citation_author")
		})
		.into_iter()
		.filter_map(|(_, el)| {
			el.attr("content")
				.filter(|s| !s.is_empty())
				.map(str::to_owned)
		})
		.collect();
		let abs = dom_find_all(&doc, all.clone(), |el| el.name() == "h5")
			.into_iter()
			.find(|(_, el)| dom_text(&doc, el.children()).contains("Abstract"))
			.and_then(|(i, _)| {
				dom_elements(&doc, all.clone())
					.filter(|(_, el)| el.children().contains(&i))
					.last()
			})
			.and_then(|(_, p)| dom_find(&doc, p.children(), |el| el.name() == "p"))
			.map(|(_, el)| dom_text(&doc, el.children()).trim().to_owned())
			.filter(|s| !s.is_empty())
			.or_else(|| meta(&doc, "description"))
			.unwrap_or_else(|| "No abstract available.".to_owned());
		let kw = dom_find(&doc, all, |el| dom_has_class(el, "keywords"))
			.map(|(_, el)| {
				dom_text(&doc, el.children())
					.replacen("Keywords:", "", 1)
					.trim()
					.to_owned()
			})
			.filter(|s| !s.is_empty());
		let mut md = Md::new(&title);
		md.list_kv("Authors", &authors)
			.kv("Date", meta(&doc, "citation_publication_date"))
			.kv_req("ePrint", &paper_id)
			.kv("Keywords", kw)
			.hr_section("Abstract", Some(abs))
			.nl()
			.done("iacr", title, "Fetched from IACR ePrint Archive")
	})
}

fn meta(doc: &Doc<'_>, name: &str) -> Option<String> {
	dom_find(doc, 0..doc.len(), |el| el.name() == "meta" && el.attr("name") == Some(name))
		.and_then(|(_, el)| el.attr("content"))
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
}

#[cfg(test)]
mod tests {
	use super::super::{Fetched, testing::run};

	const PAGE: &str = r#"<html><head>
<meta name="citation_title" content="Meta Title">
<meta name="citation_author" content="Alice Author">
<meta name="citation_author" content="Bob Builder">
<meta name="citation_author" content="">
<meta name="citation_publication_date" content="2023-01-17">
<meta name="description" content="Meta abstract.">
</head><body>
<h3 class="mb-3">A Title That Wins</h3>
<div class="container"><h5>Abstract</h5><p>The abstract paragraph.</p></div>
<div class="keywords">Keywords: crypto, proofs</div>
</body></html>"#;

	#[test]
	fn a_paper_page_renders_its_metadata_and_abstract() {
		let mut requests = Vec::new();
		let done = run("https://eprint.iacr.org/2023/123", |request| {
			requests.push(request.url.clone());
			Fetched::text("text/html", PAGE)
		})
		.unwrap();
		assert_eq!(requests, ["https://eprint.iacr.org/2023/123"]);
		assert_eq!((done.method, done.title.as_deref()), ("iacr", Some("A Title That Wins")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# A Title That Wins\n\n**Authors:** Alice Author, Bob Builder\n**Date:** \
			 2023-01-17\n**ePrint:** 2023/123\n**Keywords:** crypto, proofs\n"
		));
		assert!(md.ends_with("\n---\n\n## Abstract\n\nThe abstract paragraph.\n\n"));
		assert_eq!(done.notes, ["Fetched from IACR ePrint Archive"]);
	}

	#[test]
	fn meta_tags_stand_in_for_a_missing_heading_and_abstract() {
		let page = r#"<html><head>
<meta name="citation_title" content="Meta Title">
<meta name="description" content="Meta abstract.">
</head><body><p>Nothing else.</p></body></html>"#;
		let done =
			run("https://eprint.iacr.org/2023/123", |_| Fetched::text("text/html", page)).unwrap();
		assert_eq!(done.title.as_deref(), Some("Meta Title"));
		assert!(
			done
				.markdown
				.contains("**ePrint:** 2023/123\n\n---\n\n## Abstract\n\nMeta abstract.\n\n")
		);
		assert!(!done.markdown.contains("**Authors:**"));
		assert!(!done.markdown.contains("**Keywords:**"));

		let bare =
			run("https://eprint.iacr.org/2023/123", |_| Fetched::text("text/html", "<p>Nothing.</p>"))
				.unwrap();
		assert!(
			bare
				.markdown
				.starts_with("# IACR ePrint Paper\n\n**ePrint:** 2023/123\n")
		);
		assert!(
			bare
				.markdown
				.ends_with("## Abstract\n\nNo abstract available.\n\n")
		);

		let nested = run("https://eprint.iacr.org/foo/2023/123", |request| {
			assert_eq!(request.url, "https://eprint.iacr.org/2023/123");
			Fetched::text("text/html", "<p>Nothing.</p>")
		})
		.unwrap();
		assert!(nested.markdown.contains("**ePrint:** 2023/123\n"));
	}

	#[test]
	fn other_pages_pdfs_and_failed_requests_fall_through() {
		assert_eq!(run("https://eprint.iacr.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://eprint.iacr.org/2023/abc", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://eprint.iacr.org/23/123", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/2023/123", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://eprint.iacr.org/2023/123.pdf", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://eprint.iacr.org/2023/123", |_| Fetched::status(500)), None);
	}
}
