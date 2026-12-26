//! Ollama models: combine the public tags index with model-page metadata.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Fetched, Site, decode_segment, fetch,
	helpers::{Md, host_segs, push_unique},
	segment, str_of,
};
use crate::dom::{self, Doc, Node};

pub const SITE: Site = Site { name: "ollama", open };

const TAGS: &str = "https://ollama.com/api/tags";
const MAX_TAGS: usize = 40;
const RESERVED: &[&str] = &[
	"library", "models", "blog", "docs", "download", "cloud", "signin", "signout", "search", "api",
	"terms", "privacy", "license", "settings", "pricing", "account",
];

fn base_ref(model: &str) -> &str {
	model.split_once(':').map_or(model, |(b, _)| b)
}

fn model_name(model: &Value) -> &str {
	model["model"]
		.as_str()
		.or_else(|| model["name"].as_str())
		.unwrap_or_default()
}

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["ollama.com", "www.ollama.com"])?;
	let (ns, model, shorthand) = match segs.as_slice() {
		["library", m, ..] => (None, decode_segment(m)?, false),
		[f, ..] if RESERVED.contains(&base_ref(f)) => return None,
		[f, m, ..] => (Some(decode_segment(f)?), decode_segment(m)?, false),
		[f] => (None, decode_segment(f)?, true),
		_ => return None,
	};
	let model_base = base_ref(&model);
	let page_url = format!(
		"{}/{}/{}",
		url.origin().ascii_serialization(),
		segment(ns.as_deref().unwrap_or("library")),
		segment(model_base)
	);
	let (base, tag) = match ns {
		Some(ns) => (
			format!("{ns}/{model_base}"),
			(ns.contains(':') || model.contains(':')).then(|| format!("{ns}/{model}")),
		),
		None => (model_base.to_owned(), model.contains(':').then(|| model.into_owned())),
	};
	fetch(Fetch::get(TAGS).accept_json(), move |reply, _| {
		let models = reply
			.json_value()
			.and_then(|mut d| Some(std::mem::take(d.get_mut("models")?.as_array_mut()?)));
		let has_index = models.is_some();
		let mut matches = models.unwrap_or_default();
		matches.retain(|m| {
			let n = model_name(m);
			matches!(n.as_bytes().get(base.len()), None | Some(b':'))
				&& n
					.get(..base.len())
					.is_some_and(|p| p.eq_ignore_ascii_case(&base))
		});
		if shorthand
			&& has_index
			&& (matches.is_empty()
				|| tag.as_ref().is_some_and(|t| {
					!matches
						.iter()
						.any(|m| model_name(m).eq_ignore_ascii_case(t))
				})) {
			return None;
		}
		fetch(Fetch::get(page_url), move |reply, _| render(base, tag.as_deref(), &matches, reply))
	})
}

fn page_details<'a>(doc: &'a Doc<'a>, base: &str) -> (Option<&'a str>, Vec<String>, Vec<&'a str>) {
	let (mut descs, mut params, mut tags) = ([None; 3], Vec::new(), Vec::new());
	for node in doc {
		let Node::Tag(el) = node else { continue };
		match el.name() {
			"meta" => {
				let rank = if el
					.attr("name")
					.is_some_and(|n| n.eq_ignore_ascii_case("description"))
				{
					Some(0)
				} else {
					el.attr("property").and_then(|p| {
						["og:description", "twitter:description"]
							.into_iter()
							.position(|k| p.eq_ignore_ascii_case(k))
							.map(|i| i + 1)
					})
				};
				if let Some(r) = rank
					&& descs[r].is_none()
				{
					descs[r] = el.attr("content").map(str::trim).filter(|s| !s.is_empty());
				}
			},
			"span" if el.has_attr("x-test-size") => {
				if let Some(t) = doc
					.single_text(el.children())
					.map(str::trim)
					.filter(|s| !s.is_empty())
				{
					push_unique(&mut params, t.to_uppercase());
				}
			},
			_ => {},
		}
		if let Some(tag) = el
			.attr("href")
			.and_then(|l| l.strip_prefix("/library/"))
			.map(str::trim)
			&& (tag == base || tag.strip_prefix(base).is_some_and(|s| s.starts_with(':')))
		{
			push_unique(&mut tags, tag);
		}
	}
	(descs.into_iter().flatten().next(), params, tags)
}

fn render(base: String, tag: Option<&str>, models: &[Value], page: Fetched) -> Option<Action> {
	if !page.ok() && models.is_empty() {
		return None;
	}
	let html = page.body_text();
	let doc = html
		.as_deref()
		.and_then(|h| dom::parse(h).ok())
		.unwrap_or_default();
	let (desc, page_params, page_tags) = page_details(&doc, &base);
	let selected = tag.and_then(|t| models.iter().find(|m| model_name(m) == t));
	let mut params = Vec::new();
	for m in selected.map_or(models, std::slice::from_ref) {
		if let Some(s) = str_of(&m["details"], "parameter_size") {
			push_unique(&mut params, s.to_uppercase());
		}
	}
	for s in page_params {
		push_unique(&mut params, s);
	}
	let mut md = Md::new(&base);
	md.desc(desc)
		.kv_req("Model", &base)
		.kv("Tag", tag)
		.list_kv("Parameters", &params);
	if let Some(sz) = selected
		.and_then(|m| m["size"].as_f64())
		.filter(|&s| s != 0.0)
	{
		md.kv_req("Size", fmt_bytes(sz));
	} else {
		let mut sizes = models.iter().filter_map(|m| m["size"].as_f64());
		if let Some(first) = sizes.next() {
			let (min, max) = sizes.fold((first, first), |(a, b), s| (a.min(s), b.max(s)));
			if min == max {
				md.kv_req("Size", fmt_bytes(min));
			} else {
				md.kv_req("Size Range", format_args!("{} - {}", fmt_bytes(min), fmt_bytes(max)));
			}
		}
	}
	let mut tags = Vec::new();
	for m in models {
		let n = model_name(m);
		if !n.is_empty() {
			push_unique(&mut tags, n);
		}
	}
	if tags.is_empty() {
		tags = page_tags;
	}
	if !tags.is_empty() {
		tags.sort_unstable_by_key(|&t| (!t.ends_with(":latest"), t));
		let items: Vec<_> = tags
			.iter()
			.take(MAX_TAGS)
			.map(|t| format!("`{t}`"))
			.collect();
		md.fmt(format_args!("**Available Tags:** {}", items.join(", ")));
		if tags.len() > MAX_TAGS {
			md.fmt(format_args!(" […{} tags elided…]", tags.len() - MAX_TAGS));
		}
		md.nl();
	}
	let mut done = Done::new(md.finish(), "ollama")
		.title(base)
		.note("Fetched via Ollama API");
	if page.ok() && !page.url.is_empty() {
		done.url = Some(page.url);
	}
	done.finish()
}

fn fmt_bytes(size: f64) -> String {
	const KB: f64 = 1024.0;
	if size < KB {
		return format!("{size}B");
	}
	let (div, unit) = if size < KB * KB {
		(KB, "KB")
	} else if size < KB * KB * KB {
		(KB * KB, "MB")
	} else {
		(KB * KB * KB, "GB")
	};
	format!("{:.1}{unit}", (size * 10.0 / div).round() / 10.0)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{super::testing::run, *};

	#[test]
	fn shorthands_and_namespaced_tags_combine_index_and_page_metadata() {
		for (path, page, sizes, aggregate) in [
			("/llama", "https://www.ollama.com/library/llama", "8.0B, 70B, 8B", true),
			("/acme/llama%3A8b/blobs/foo", "https://www.ollama.com/acme/llama", "8.0B, 8B", false),
		] {
			let base = if aggregate { "llama" } else { "acme/llama" };
			let done = run(&format!("https://www.ollama.com{path}"), |request| {
				if request.url == TAGS {
					return Fetched::json(&json!({"models": [
						{"model": format!("{base}:8b"), "size": 4096, "details": {"parameter_size": "8.0b"}},
						{"name": format!("{base}:latest"), "size": 8192, "details": {"parameter_size": "70b"}}
					]}));
				}
				assert_eq!(request.url, page);
				Fetched::text("text/html", r#"<meta property="og:description" content="Fallback"><meta name="description" content="Model &amp; friends"><span x-test-size>8B</span>"#)
			}).unwrap();
			assert_eq!(done.method, "ollama");
			assert_eq!(done.url.as_deref(), Some(page));
			assert!(
				done
					.markdown
					.contains(&format!("# {base}\n\nModel & friends\n\n**Model:** {base}"))
			);
			assert!(
				done
					.markdown
					.contains(&format!("**Parameters:** {sizes}\n"))
			);
			assert!(
				done
					.markdown
					.contains(&format!("**Available Tags:** `{base}:latest`, `{base}:8b`"))
			);
			if aggregate {
				assert!(done.markdown.contains("**Size Range:** 4.0KB - 8.0KB"));
			} else {
				assert!(
					done.markdown.contains("**Tag:** acme/llama:8b")
						&& done.markdown.contains("**Size:** 4.0KB")
				);
			}
		}
	}

	#[test]
	fn canonical_library_pages_fall_back_to_html_when_the_tags_index_is_unavailable() {
		let done = run("https://ollama.com/library/special:13b/tags", |request| {
			if request.url == TAGS {
				return Fetched::status(503);
			}
			assert_eq!(request.url, "https://ollama.com/library/special");
			Fetched::text("text/html", r#"<meta property="twitter:description" content="A &quot;custom&quot; model"><span x-test-size>13b</span><a href="/library/special:13b">13b</a><a href="/library/special:latest">latest</a>"#)
		}).unwrap();
		assert!(done.markdown.contains("A \"custom\" model"));
		assert!(
			done
				.markdown
				.contains("**Parameters:** 13B\n**Available Tags:** `special:latest`, `special:13b`")
		);

		let done = run("https://ollama.com/library/special:13b", |request| {
			if request.url == TAGS {
				Fetched::json(&json!({"models": [{"name": "special:13b", "size": 1024}]}))
			} else {
				Fetched::status(503)
			}
		})
		.unwrap();
		assert_eq!(done.url, None);
		assert!(
			done
				.markdown
				.contains("**Size:** 1.0KB\n**Available Tags:** `special:13b`")
		);
	}

	#[test]
	fn unrelated_routes_and_absent_shorthand_tags_decline_without_a_page_fetch() {
		assert_eq!(run("https://ollama.com/blog/article", |_| panic!("no fetch expected")), None);
		for path in ["/turbo", "/llama:2b"] {
			assert_eq!(
				run(&format!("https://ollama.com{path}"), |request| {
					assert_eq!(request.url, TAGS);
					Fetched::json(&json!({"models": [{"model": "llama:8b"}]}))
				}),
				None
			);
		}
		assert_eq!(run("https://ollama.com/library/llama", |_| Fetched::status(503)), None);
	}
}
