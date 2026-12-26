//! pkg.go.dev (`pkg.go.dev/<module>[@<version>]`): the module's published
//! version from the Go module proxy, then the package page's synopsis,
//! documentation, index and imports.

use std::fmt::Write as _;

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{dom_escape, dom_find, dom_find_all, dom_has_class, dom_text},
	html_to_markdown, segment, str_of,
};
use crate::dom::{self, Doc, Node};

/// Registry entry.
pub const SITE: Site = Site { name: "go-pkg", open };

const PROXY: &str = "https://proxy.golang.org";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "pkg.go.dev" {
		return None;
	}
	let path = url.path().strip_prefix('/').filter(|p| !p.is_empty())?;
	let (module, version) = match path.split_once('@') {
		Some((m, rest)) => (m.to_owned(), rest.split('/').next().unwrap_or(rest).to_owned()),
		None => (path.to_owned(), "latest".to_owned()),
	};
	let page = url.as_str().to_owned();
	// Stdlib packages (`net/http`, `fmt`: no dot in first segment) have no proxy
	// entry.
	if !module.split('/').next().unwrap_or_default().contains('.') {
		return page_action(page, "std".to_owned(), version, None, true);
	}
	let latest = version == "latest";
	let api = if latest {
		format!("{PROXY}/{}/@latest", segment(&module))
	} else {
		format!("{PROXY}/{}/@v/{}.info", segment(&module), segment(&version))
	};
	fetch(Fetch::get(api).accept_json(), move |reply, _| {
		let info = reply.json_value();
		let version = if latest {
			info
				.as_ref()
				.and_then(|v| str_of(v, "Version"))
				.map_or(version, str::to_owned)
		} else {
			version
		};
		page_action(page, module, version, info, false)
	})
}

fn page_action(
	page: String,
	module: String,
	version: String,
	info: Option<Value>,
	stdlib: bool,
) -> Option<Action> {
	fetch(Fetch::get(page), move |reply, _| {
		let (title, md, mut notes) =
			read_page(&reply.body_text()?, &module, &version, info.as_ref(), stdlib)?;
		if let Some(info) = info.as_ref() {
			notes.push(format!(
				"published {}",
				info.get("Time").and_then(Value::as_str).unwrap_or_default()
			));
		}
		let mut done = Done::new(md, "go-pkg").title(title);
		for note in notes {
			done = done.note(note);
		}
		done.finish()
	})
}

fn read_page(
	html: &str,
	module: &str,
	version: &str,
	info: Option<&Value>,
	stdlib: bool,
) -> Option<(String, String, Vec<String>)> {
	let doc = dom::parse(html).ok()?;
	let all = 0..doc.len();
	let mut notes = Vec::new();
	let module = if stdlib {
		module.to_owned()
	} else {
		dom_find(&doc, all.clone(), |e| dom_has_class(e, "go-Breadcrumb"))
			.and_then(|(_, b)| {
				dom_find(&doc, b.children(), |e| {
					e.name() == "a" && e.attr("href").is_some_and(|h| h.starts_with('/'))
				})
			})
			.and_then(|(_, a)| a.attr("href"))
			.map_or_else(
				|| module.to_owned(),
				|h| {
					h.trim_start_matches('/')
						.split('@')
						.next()
						.unwrap_or_default()
						.to_owned()
				},
			)
	};
	let version = if info.is_some() {
		version.to_owned()
	} else {
		dom_find(&doc, all.clone(), |e| dom_has_class(e, "go-Chip"))
			.map(|(_, c)| dom_text(&doc, c.children()).trim().to_owned())
			.filter(|t| t.starts_with('v') || t.starts_with("go"))
			.unwrap_or_else(|| version.to_owned())
	};
	let license =
		dom_find(&doc, all.clone(), |e| e.attr("data-test-id") == Some("UnitHeader-license"))
			.map(|(_, e)| dom_text(&doc, e.children()).trim().to_owned())
			.filter(|l| !l.is_empty())
			.unwrap_or_else(|| "Unknown".to_owned());
	let import_path = dom_find(&doc, all.clone(), |e| {
		e.name() == "input" && e.attr("data-test-id") == Some("UnitHeader-importPath")
	})
	.and_then(|(_, e)| e.attr("value"))
	.filter(|v| !v.is_empty())
	.map_or_else(|| module.clone(), str::to_owned);

	let mut out = vec![
		format!("# {import_path}"),
		String::new(),
		format!("**Module:** {module}"),
		format!("**Version:** {version}"),
		format!("**License:** {license}"),
		String::new(),
	];
	if let Some(syn) = dom_find(&doc, all.clone(), |e| dom_has_class(e, "go-Main-headerContent"))
		.and_then(|(_, h)| dom_find(&doc, h.children(), |e| e.name() == "p"))
		.map(|(_, p)| dom_text(&doc, p.children()).trim().to_owned())
		.filter(|s| !s.is_empty())
	{
		out.extend(["## Synopsis".to_owned(), String::new(), syn, String::new()]);
	}
	if let Some((_, sec)) = dom_find(&doc, all, |e| e.attr("id") == Some("section-documentation")) {
		out.extend(["## Documentation".to_owned(), String::new()]);
		if let Some((_, msg)) = dom_find(&doc, sec.children(), |e| dom_has_class(e, "go-Message")) {
			out.push(
				html_to_markdown(&inner_html(&doc, msg.children()), None)
					.trim()
					.to_owned(),
			);
			out.push(String::new());
		}
		if let Some((_, content)) =
			dom_find(&doc, sec.children(), |e| dom_has_class(e, "Documentation-content"))
		{
			let parts: Vec<_> = dom_find_all(&doc, content.children(), |e| e.name() == "p")
				.into_iter()
				.take(3)
				.map(|(_, p)| {
					html_to_markdown(&inner_html(&doc, p.children()), None)
						.trim()
						.to_owned()
				})
				.filter(|t| !t.is_empty())
				.collect();
			if !parts.is_empty() {
				out.extend([parts.join("\n\n"), String::new()]);
			}
		}
	}
	list_section(
		&doc,
		"section-index",
		"Documentation-indexList",
		"Index",
		"exports",
		50,
		true,
		&mut out,
		&mut notes,
	);
	list_section(
		&doc,
		"section-imports",
		"go-Message",
		"Imports",
		"imports",
		20,
		false,
		&mut out,
		&mut notes,
	);
	Some((import_path, out.join("\n"), notes))
}

#[allow(
	clippy::too_many_arguments,
	reason = "section renderer takes document, selectors, labels, and output buffers"
)]
fn list_section(
	doc: &Doc<'_>,
	sec_id: &str,
	list_class: &str,
	heading: &str,
	noun: &str,
	limit: usize,
	via_li: bool,
	out: &mut Vec<String>,
	notes: &mut Vec<String>,
) {
	let Some((_, sec)) = dom_find(doc, 0..doc.len(), |e| e.attr("id") == Some(sec_id)) else {
		return;
	};
	let Some((_, list)) = dom_find(doc, sec.children(), |e| dom_has_class(e, list_class)) else {
		return;
	};
	out.extend([format!("## {heading}"), String::new()]);
	let items: Vec<_> =
		dom_find_all(doc, list.children(), |e| e.name() == if via_li { "li" } else { "a" })
			.into_iter()
			.filter_map(|(_, el)| {
				let (_, link) = if via_li {
					dom_find(doc, el.children(), |e| e.name() == "a")?
				} else {
					(0, el)
				};
				let name = dom_text(doc, link.children());
				let name = name.trim();
				(!name.is_empty()).then(|| format!("- {name}"))
			})
			.collect();
	if items.is_empty() {
		return;
	}
	out.push(
		items
			.iter()
			.take(limit)
			.cloned()
			.collect::<Vec<_>>()
			.join("\n"),
	);
	if items.len() > limit {
		notes.push(format!("showing {limit} of {} {noun}", items.len()));
		out.push(format!("\n[…{} {noun} elided…]", items.len() - limit));
	}
	out.push(String::new());
}

fn inner_html(doc: &Doc<'_>, range: std::ops::Range<usize>) -> String {
	let mut out = String::new();
	for node in doc.iter_range(range) {
		write_node(doc, &node, &mut out);
	}
	out
}

fn write_node(doc: &Doc<'_>, node: &Node, out: &mut String) {
	match node {
		Node::Text(text) => dom_escape(text, false, out),
		Node::Tag(el) => {
			let _ = write!(out, "<{}", el.name());
			let attrs: &[&str] = match el.name() {
				"a" => &["href"],
				"img" => &["src", "alt"],
				_ => &[],
			};
			for &name in attrs {
				if let Some(val) = el.attr(name) {
					let _ = write!(out, " {name}=\"");
					dom_escape(val, true, out);
					out.push('"');
				}
			}
			out.push('>');
			for child in doc.iter_range(el.children()) {
				write_node(doc, &child, out);
			}
			let _ = write!(out, "</{}>", el.name());
		},
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	const PAGE: &str = r##"<html><body>
<div class="go-Breadcrumb"><a href="/github.com/example/mod@v1.2.3">github.com/example/mod</a></div>
<div class="go-Chip">v1.2.3</div>
<a data-test-id="UnitHeader-license">MIT</a>
<input data-test-id="UnitHeader-importPath" value="github.com/example/mod/sub">
<div class="go-Main-headerContent"><p>A demo package.</p></div>
<section id="section-documentation">
<div class="go-Message"><p>Overview of <a href="/other">other</a>.</p></div>
<div class="Documentation-content"><p>First paragraph.</p><p>Second.</p><p>Third.</p><p>Fourth.</p></div>
</section>
<section id="section-index"><ul class="Documentation-indexList">
<li><a href="#Foo">Foo</a></li><li><a href="#Bar">Bar</a></li>
</ul></section>
<section id="section-imports"><div class="go-Message"><a href="/fmt">fmt</a><a href="/os">os</a></div></section>
</body></html>"##;

	#[test]
	fn a_package_page_reads_the_proxy_then_the_page() {
		let mut requests = Vec::new();
		let done = run("https://pkg.go.dev/github.com/example/mod/sub", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://proxy.golang.org") {
				Fetched::json(&json!({ "Version": "v1.2.3", "Time": "2024-01-01T00:00:00Z" }))
			} else {
				Fetched::text("text/html", PAGE)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://proxy.golang.org/github.com%2Fexample%2Fmod%2Fsub/@latest",
			"https://pkg.go.dev/github.com/example/mod/sub"
		]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("go-pkg", Some("github.com/example/mod/sub"))
		);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# github.com/example/mod/sub\n\n**Module:** github.com/example/mod\n**Version:** \
			 v1.2.3\n**License:** MIT\n"
		));
		assert!(md.contains("## Synopsis\n\nA demo package.\n"));
		assert!(md.contains("## Documentation\n\nOverview of"));
		assert!(md.contains("First paragraph.\n\nSecond.\n\nThird.\n"));
		assert!(!md.contains("Fourth."));
		assert!(md.contains("## Index\n\n- Foo\n- Bar\n"));
		assert!(md.contains("## Imports\n\n- fmt\n- os\n"));
		assert_eq!(done.notes, ["published 2024-01-01T00:00:00Z"]);
	}

	#[test]
	fn a_standard_library_page_takes_one_request_and_its_version_chip() {
		let mut requests = Vec::new();
		let page = r#"<html><body><div class="go-Chip">go1.22.0</div>
		<input data-test-id="UnitHeader-importPath" value="net/http">
		<div class="go-Main-headerContent"><p>Package http provides HTTP client and server implementations.</p></div>
		</body></html>"#;
		let done = run("https://pkg.go.dev/net/http", |request| {
			requests.push(request.url.clone());
			Fetched::text("text/html", page)
		})
		.unwrap();
		assert_eq!(requests, ["https://pkg.go.dev/net/http"]);
		assert_eq!(done.title.as_deref(), Some("net/http"));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# net/http\n\n**Module:** std\n**Version:** go1.22.0\n**License:** Unknown\n"
		));
		assert!(md.contains(
			"## Synopsis\n\nPackage http provides HTTP client and server implementations.\n"
		));
		assert!(done.notes.is_empty());
	}

	#[test]
	fn other_pages_and_failed_requests_fall_through() {
		assert_eq!(run("https://pkg.go.dev/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://go.dev/net/http", |_| panic!("no fetch expected")), None);
		let mut requests = Vec::new();
		let versioned = run("https://pkg.go.dev/github.com/example/mod@v1.2.3", |request| {
			requests.push(request.url.clone());
			Fetched::status(404)
		});
		assert_eq!(versioned, None);
		assert_eq!(requests, [
			"https://proxy.golang.org/github.com%2Fexample%2Fmod/@v/v1.2.3.info",
			"https://pkg.go.dev/github.com/example/mod@v1.2.3"
		]);
	}
}
