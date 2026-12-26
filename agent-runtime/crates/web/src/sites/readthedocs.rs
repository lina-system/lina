//! Read the Docs (`*.readthedocs.io`, `readthedocs.org`): the page's main
//! content, preferring the raw source its Edit link points at.

use std::{fmt::Write as _, ops::Range};

use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{decode_lossy, dom_escape, dom_find, dom_has_class, dom_text, strip_suffix_icase},
	html_to_markdown,
};
use crate::dom::{self, Doc, Node};

/// Registry entry.
pub const SITE: Site = Site { name: "readthedocs", open };

const MAX_SOURCE_BYTES: usize = 1_000_000;
const KEPT_ATTRS: [&str; 6] = ["href", "src", "alt", "title", "id", "class"];
const REMOVED_CLASSES: [&str; 6] =
	["headerlink", "viewcode-link", "sidebar", "related", "sphinxsidebar", "toctree-wrapper"];
const DOCS_ROOT_DIR: [&str; 6] = ["docs", "doc", "documentation", "source", "src", "content"];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let host = url.host_str()?;
	if !(host.ends_with(".readthedocs.io")
		|| matches!(host, "readthedocs.org" | "www.readthedocs.org"))
	{
		return None;
	}
	let requested = url.clone();
	fetch(Fetch::get(url.as_str()), move |reply, _| {
		let html = reply.body_text()?;
		let final_url = Url::parse(&reply.url).ok().unwrap_or(requested);
		let doc = dom::parse(&html).ok()?;
		let mut notes = Vec::new();
		let all = 0..doc.len();
		let root = [
			dom_find(&doc, all.clone(), |t| dom_has_class(t, "document")),
			dom_find(&doc, all.clone(), |t| {
				t.attr("role").is_some_and(|r| {
					r.split_ascii_whitespace()
						.any(|x| x.eq_ignore_ascii_case("main"))
				})
			}),
			dom_find(&doc, all.clone(), |t| t.name() == "main"),
			dom_find(&doc, all.clone(), |t| dom_has_class(t, "rst-content")),
			dom_find(&doc, all.clone(), |t| dom_has_class(t, "body")),
		]
		.into_iter()
		.flatten()
		.next()
		.or_else(|| {
			notes.push("Using full body content (no main content div found)".to_owned());
			dom_find(&doc, all, |t| t.name() == "body")
		});
		let content = root.map_or_else(String::new, |(_, el)| {
			let mut buf = String::new();
			serialize(&doc, el.children(), &mut buf);
			html_to_markdown(&buf, None).trim().to_owned()
		});
		let Some(source) = edit_source(&doc, final_url.path(), &mut notes) else {
			return finish(content, notes);
		};
		fetch(Fetch::get(source.clone()), move |reply, _| {
			match reply
				.body_text()
				.filter(|t| !t.is_empty() && t.len() < MAX_SOURCE_BYTES)
			{
				Some(text) => {
					notes.push(format!("Fetched raw source from {source}"));
					done_with_notes(text, notes)
				},
				None => finish(content, notes),
			}
		})
	})
}

fn finish(mut content: String, mut notes: Vec<String>) -> Option<Action> {
	if content.is_empty() {
		"No content extracted from Read the Docs page".clone_into(&mut content);
		notes.push("Failed to extract content".to_owned());
	}
	done_with_notes(content, notes)
}

fn done_with_notes(content: String, notes: Vec<String>) -> Option<Action> {
	let mut done = Done::new(content, "readthedocs");
	for note in notes {
		done = done.note(note);
	}
	done.finish()
}

fn serialize(doc: &Doc<'_>, range: Range<usize>, out: &mut String) {
	let mut i = range.start;
	while i < range.end {
		match doc.node(i) {
			Node::Text(text) => {
				dom_escape(text, true, out);
				i += 1;
			},
			Node::Tag(tag) => {
				if matches!(tag.name(), "nav" | "footer")
					|| REMOVED_CLASSES.iter().any(|c| dom_has_class(tag, c))
				{
					i = tag.end();
					continue;
				}
				let _ = write!(out, "<{}", tag.name());
				for key in KEPT_ATTRS {
					if let Some(val) = tag.attr(key) {
						let _ = write!(out, " {key}=\"");
						dom_escape(val, true, out);
						out.push('"');
					}
				}
				out.push('>');
				serialize(doc, tag.children(), out);
				let _ = write!(out, "</{}>", tag.name());
				i = tag.end();
			},
		}
	}
}

fn edit_source(doc: &Doc<'_>, final_path: &str, notes: &mut Vec<String>) -> Option<String> {
	let version = match final_path.split('/').collect::<Vec<_>>().as_slice() {
		[_, lang, ver, _, ..] if !lang.is_empty() && !ver.is_empty() => Some(*ver),
		_ => None,
	};
	let page = doc_path(final_path.split('/').skip(3), false);
	for node in doc {
		let Node::Tag(tag) = node else { continue };
		let Some(href) = (tag.name() == "a").then(|| tag.attr("href")).flatten() else {
			continue;
		};
		if !(href.contains("github.com") || href.contains("gitlab.com"))
			|| !dom_text(doc, tag.children())
				.to_ascii_lowercase()
				.contains("edit")
		{
			continue;
		}
		// Only the page's own Edit link names the file this page was built from.
		let Some((reference, file)) = source_link(href) else {
			continue;
		};
		if !builds_page(&doc_path(file.split('/'), true), &page) {
			continue;
		}
		if !version.is_some_and(|s| matches!(s, "latest" | "stable") || s == reference) {
			notes.push(format!(
				"Skipped raw source from {href}: repository ref does not match documentation version \
				 {}",
				version.unwrap_or("(unknown)")
			));
			continue;
		}
		return Some(
			href
				.replacen("/blob/", "/raw/", 1)
				.replacen("/edit/", "/raw/", 1),
		);
	}
	None
}

fn source_link(href: &str) -> Option<(&str, &str)> {
	let (at, len) = ["/blob/", "/raw/", "/edit/"]
		.into_iter()
		.filter_map(|m| href.find(m).map(|at| (at, m.len())))
		.min_by_key(|&(at, _)| at)?;
	let (reference, rest) = href.get(at + len..)?.split_once('/')?;
	let file = rest.split(['#', '?']).next().unwrap_or("");
	(!reference.is_empty() && !file.is_empty()).then_some((reference, file))
}

struct DocPath {
	segments: Vec<String>,
	index:    bool,
}

fn doc_path<'a>(segments: impl Iterator<Item = &'a str>, is_source: bool) -> DocPath {
	let mut parts: Vec<_> = segments
		.filter(|s| !s.is_empty())
		.map(decode_lossy)
		.collect();
	let last = parts.pop().map(|seg| {
		if is_source {
			match seg.rfind('.') {
				Some(dot) if dot + 1 != seg.len() => seg[..dot].to_owned(),
				_ => seg,
			}
		} else {
			[".html", ".htm"]
				.into_iter()
				.find_map(|ext| strip_suffix_icase(&seg, ext))
				.map_or_else(|| seg.clone(), str::to_owned)
		}
	});
	let index = last
		.as_ref()
		.is_none_or(|l| l.eq_ignore_ascii_case("index") || l.eq_ignore_ascii_case("readme"));
	if !index && let Some(last) = last {
		parts.push(last);
	}
	DocPath { segments: parts, index }
}

fn builds_page(source: &DocPath, page: &DocPath) -> bool {
	if page.segments.is_empty() {
		return source.index
			&& source
				.segments
				.iter()
				.all(|s| DOCS_ROOT_DIR.iter().any(|r| r.eq_ignore_ascii_case(s)));
	}
	source
		.segments
		.len()
		.checked_sub(page.segments.len())
		.is_some_and(|off| source.segments[off..] == page.segments)
}

#[cfg(test)]
mod tests {
	use super::super::{Fetched, testing::run};

	const PAGE: &str = "https://niquests.readthedocs.io/en/v3.18.5/user/quickstart.html";
	const PAGE_DIR: &str = "https://niquests.readthedocs.io/en/latest/misc/deployment/";
	const QUICKSTART: &str = "<html><body><div class=\"document\"><h1>Quickstart</h1><p>Versioned \
	                          v3.18.5 quickstart content.</p></div><a href=\"{HREF}\">Edit on \
	                          GitHub</a></body></html>";

	fn page(href: &str) -> String {
		QUICKSTART.replace("{HREF}", href)
	}

	#[test]
	fn falls_back_to_the_page_when_the_edit_link_targets_another_branch() {
		let mut requests = 0;
		let done = run(PAGE, |request| {
			requests += 1;
			if request.url.contains("github.com") {
				Fetched::text("text/plain", "MAIN BRANCH RST SOURCE")
			} else {
				Fetched::text(
					"text/html",
					page("https://github.com/jawah/niquests/blob/main/docs/user/quickstart.rst"),
				)
			}
		})
		.unwrap();
		assert_eq!(requests, 1);
		assert_eq!(done.method, "readthedocs");
		assert!(done.markdown.contains("Versioned v3.18.5"));
		assert!(!done.markdown.contains("MAIN BRANCH RST SOURCE"));
		assert!(!done.notes.join("\n").contains("Fetched raw source"));
		assert!(
			done
				.notes
				.join("\n")
				.contains("repository ref does not match documentation version v3.18.5")
		);
	}

	#[test]
	fn fetches_raw_source_when_the_edit_link_ref_matches_the_version() {
		let mut requests = Vec::new();
		let done = run(PAGE, |request| {
			requests.push(request.url.clone());
			if request.url.contains("github.com") {
				Fetched::text("text/plain", "VERSIONED RAW SOURCE")
			} else {
				Fetched::text(
					"text/html",
					page("https://github.com/jawah/niquests/blob/v3.18.5/docs/user/quickstart.rst"),
				)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			PAGE.to_owned(),
			"https://github.com/jawah/niquests/raw/v3.18.5/docs/user/quickstart.rst".to_owned()
		]);
		assert_eq!(done.markdown, "VERSIONED RAW SOURCE");
		assert_eq!(done.notes, ["Fetched raw source from https://github.com/jawah/niquests/raw/v3.18.5/docs/user/quickstart.rst"]);
	}

	#[test]
	fn floating_latest_versions_take_any_ref() {
		let done = run("https://niquests.readthedocs.io/en/latest/user/quickstart.html", |request| {
			if request.url.contains("github.com") {
				Fetched::text("text/plain", "MAIN BRANCH RST SOURCE")
			} else {
				Fetched::text(
					"text/html",
					page("https://github.com/jawah/niquests/blob/main/docs/user/quickstart.rst"),
				)
			}
		})
		.unwrap();
		assert_eq!(done.notes, ["Fetched raw source from https://github.com/jawah/niquests/raw/main/docs/user/quickstart.rst"]);
	}

	#[test]
	fn ignores_body_links_to_another_repositorys_files() {
		let html = "<html><body><div class=\"document\"><h1>Deployment</h1><p>Deploy with the <a href=\"https://github.com/mother-of-all-self-hosting/mash-playbook/blob/main/docs/supported-services.md\">wide variety of open-source services</a> playbook.</p></div></body></html>";
		let mut requests = 0;
		let done = run(PAGE_DIR, |_| {
			requests += 1;
			Fetched::text("text/html", html)
		})
		.unwrap();
		assert_eq!(requests, 1);
		assert!(done.markdown.contains("Deploy with the"));
		assert!(!done.markdown.contains("UNRELATED REPOSITORY FILE"));
	}

	#[test]
	fn fetches_the_index_source_for_the_docs_root_page() {
		let done = run("https://niquests.readthedocs.io/en/latest/", |request| {
			if request.url.contains("github.com") {
				Fetched::text("text/plain", "INDEX RST SOURCE")
			} else {
				Fetched::text(
					"text/html",
					page("https://github.com/jawah/niquests/blob/main/docs/index.rst"),
				)
			}
		})
		.unwrap();
		assert_eq!(done.markdown, "INDEX RST SOURCE");
	}

	#[test]
	fn ignores_a_subsection_index_edit_link_on_the_docs_root_page() {
		let mut requests = 0;
		let done = run("https://niquests.readthedocs.io/en/latest/", |_| {
			requests += 1;
			Fetched::text(
				"text/html",
				page("https://github.com/other/project/blob/main/docs/subsection/index.rst"),
			)
		})
		.unwrap();
		assert_eq!(requests, 1);
		assert!(done.markdown.contains("Versioned v3.18.5"));
	}

	#[test]
	fn matches_a_percent_encoded_page_path() {
		let done = run(
			"https://jupyter-notebook.readthedocs.io/en/latest/examples/Importing%20Notebooks.html",
			|request| {
				if request.url.contains("github.com") {
					Fetched::text("text/plain", "NOTEBOOK SOURCE")
				} else {
					Fetched::text(
						"text/html",
						page(
							"https://github.com/jupyter/notebook/edit/main/docs/source/examples/\
							 Importing Notebooks.ipynb",
						),
					)
				}
			},
		)
		.unwrap();
		assert_eq!(done.markdown, "NOTEBOOK SOURCE");
	}

	#[test]
	fn keeps_dots_in_a_directory_style_page_name() {
		let done =
			run("https://niquests.readthedocs.io/en/latest/reference/package.module/", |request| {
				if request.url.contains("github.com") {
					Fetched::text("text/plain", "MODULE RST SOURCE")
				} else {
					Fetched::text(
					"text/html",
					page("https://github.com/jawah/niquests/blob/main/docs/reference/package.module.rst"),
				)
				}
			})
			.unwrap();
		assert_eq!(done.markdown, "MODULE RST SOURCE");
	}

	#[test]
	fn other_hosts_and_failed_pages_fall_through() {
		assert_eq!(run("https://example.test/docs/", |_| panic!("no fetch expected")), None);
		assert_eq!(run(PAGE, |_| Fetched::status(404)), None);
	}
}
