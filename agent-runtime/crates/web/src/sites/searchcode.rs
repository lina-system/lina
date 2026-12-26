//! searchcode.com. A `/codesearch/view/<id>` page is one snippet from the
//! `result` API; a search page is one query against the `codesearch_I` API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, fetch_json, host_is, leading_int, query_param},
	segment, str_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "searchcode", open };

const METHOD: &str = "searchcode";
const NOTE: &str = "Fetched via searchcode API";
const MAX_RESULTS: usize = 10;

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["searchcode.com", "www.searchcode.com"]) {
		return None;
	}
	let path = url.path();
	if let Some(id) = path
		.strip_prefix("/codesearch/view/")
		.and_then(|r| r.split('/').next())
		.filter(|id| !id.is_empty())
	{
		let id = id.to_owned();
		return fetch_json(
			format!("https://searchcode.com/api/result/{}/", segment(&id)),
			move |d, _| {
				let title = str_of(&d, "filename")
					.or_else(|| str_of(&d, "location"))
					.map_or_else(|| format!("Result {id}"), str::to_owned);
				let lines = parse_lines(d.get("lines"));
				let view = str_of(&d, "url").map_or_else(
					|| format!("https://searchcode.com/codesearch/view/{id}"),
					str::to_owned,
				);
				let mut md = Md::new(&title);
				md.raw("## Description\n\nCode snippet from searchcode.com.\n\n## Metadata\n\n");
				write_item_meta(&mut md, &d, &lines);
				md.kv_req("Result ID", &id)
					.kv_req("URL", view)
					.raw("\n## Snippet");
				md.raw(
					&code_block(&d, &lines)
						.unwrap_or_else(|| "\n\n_No snippet available._\n".to_owned()),
				);
				md.done(METHOD, title, NOTE)
			},
		);
	}
	let query = query_param(url, "q")?.into_owned();
	if query.is_empty() || !matches!(path, "/" | "/codesearch" | "/codesearch/") {
		return None;
	}
	let page = ["p", "page"]
		.into_iter()
		.find_map(|k| query_param(url, k))
		.filter(|v| !v.is_empty())
		.and_then(|v| leading_int(&v))
		.filter(|&p| p >= 0)
		.map_or(0, |p| p as u64);
	let api = format!("https://searchcode.com/api/codesearch_I/?q={}&p={page}", segment(&query));
	fetch_json(api, move |data, _| {
		let results = arr_of(&data, "results");
		let mut md = Md::new("Searchcode Results");
		md.fmt(format_args!(
			"## Description\n\nSearch results for `{query}` on searchcode.com.\n\n## \
			 Metadata\n\n**Query:** `{query}`\n**Page:** {page}\n"
		));
		let total = data
			.get("total")
			.or_else(|| data.get("total_results"))
			.and_then(Value::as_f64);
		md.kv("Total Results", total.map(format_number))
			.kv_req("Result Count", results.len())
			.kv(
				"Next Page",
				data.get("nextpage").and_then(Value::as_f64).map(|v| {
					if v.fract() == 0.0 {
						format!("{}", v as i64)
					} else {
						v.to_string()
					}
				}),
			)
			.raw("\n## Results\n\n");
		if results.is_empty() {
			md.raw("_No results found._\n");
		} else {
			for r in results.iter().take(MAX_RESULTS) {
				let title = str_of(r, "filename")
					.or_else(|| str_of(r, "location"))
					.unwrap_or("Result");
				let lines = parse_lines(r.get("lines"));
				let id = match r.get("id") {
					Some(Value::String(s)) => Some(s.clone()),
					Some(Value::Number(n)) => Some(n.to_string()),
					_ => None,
				};
				let view = str_of(r, "url")
					.map(str::to_owned)
					.or_else(|| id.map(|i| format!("https://searchcode.com/codesearch/view/{i}")));
				md.fmt(format_args!("### {title}\n\n"));
				write_item_meta(&mut md, r, &lines);
				md.kv("URL", view);
				if let Some(block) = code_block(r, &lines) {
					md.fmt(format_args!("{block}\n"));
				}
				md.nl();
			}
			if results.len() > MAX_RESULTS {
				md.fmt(format_args!("\n_Only showing first {MAX_RESULTS} results._\n"));
			}
		}
		md.done(METHOD, "Searchcode Results", NOTE)
	})
}

fn write_item_meta(md: &mut Md, d: &Value, lines: &[i64]) {
	md.kvs(d, &[
		("Repository", "repo"),
		("Language", "language"),
		("File", "filename"),
		("Location", "location"),
	]);
	let formatted = match lines.len() {
		0 => None,
		1..=10 => Some(
			lines
				.iter()
				.map(i64::to_string)
				.collect::<Vec<_>>()
				.join(", "),
		),
		n => Some(format!(
			"{}-{} ({n} lines)",
			lines.iter().min().unwrap(),
			lines.iter().max().unwrap()
		)),
	};
	md.kv("Lines", formatted);
}

fn parse_lines(value: Option<&Value>) -> Vec<i64> {
	let Some(value) = value else {
		return Vec::new();
	};
	let entry = |v: &Value| {
		v.as_i64()
			.or_else(|| v.as_f64().map(|n| n as i64))
			.or_else(|| v.as_str().and_then(leading_int))
	};
	match value {
		Value::Array(items) => items.iter().filter_map(entry).collect(),
		Value::String(text) => text
			.split(|c: char| c == ',' || c.is_whitespace())
			.filter(|p| !p.is_empty())
			.filter_map(leading_int)
			.collect(),
		_ => entry(value).into_iter().collect(),
	}
}

fn code_block(data: &Value, lines: &[i64]) -> Option<String> {
	let raw: Vec<&str> = str_of(data, "code")?
		.trim_end()
		.split('\n')
		.map(|l| l.trim_end_matches('\r'))
		.collect();
	let lang = str_of(data, "language").map_or_default(|l| l.trim().to_lowercase());
	let body = if lines.len() == raw.len() {
		raw.iter()
			.zip(lines)
			.map(|(l, n)| format!("{n}: {l}"))
			.collect::<Vec<_>>()
			.join("\n")
	} else {
		raw.join("\n")
	};
	Some(format!("\n\n```{lang}\n{body}\n```\n"))
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_snippet_page_numbers_the_lines_the_api_labelled() {
		let snippet = json!({
			"filename": "hello.py", "repo": "octo/repo", "language": "Python",
			"code": "print('a')\r\nprint('b')", "lines": [10, 11]
		});
		let mut requests = Vec::new();
		let done = run("https://searchcode.com/codesearch/view/42", |request| {
			requests.push(request.url.clone());
			Fetched::json(&snippet)
		})
		.unwrap();
		assert_eq!(requests, ["https://searchcode.com/api/result/42/"]);
		assert_eq!((done.method, done.title.as_deref()), ("searchcode", Some("hello.py")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# hello.py\n\n## Description\n\nCode snippet from searchcode.com.\n\n## Metadata\n\n"
		));
		assert!(md.contains(
			"**Repository:** octo/repo\n**Language:** Python\n**File:** hello.py\n**Lines:** 10, \
			 11\n**Result ID:** 42\n"
		));
		assert!(md.contains(
			"**URL:** https://searchcode.com/codesearch/view/42\n\n## Snippet\n\n```python\n10: \
			 print('a')\n11: print('b')\n```\n"
		));
		assert_eq!(done.notes, ["Fetched via searchcode API"]);
	}

	#[test]
	fn a_search_page_lists_ten_results_and_collapses_long_line_lists() {
		let results: Vec<serde_json::Value> = (0..11)
			.map(|index| {
				json!({
					"id": index, "filename": format!("file{index}.rs"),
					"lines": "1 2 3 4 5 6 7 8 9 10 11", "code": "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk"
				})
			})
			.collect();
		let mut requests = Vec::new();
		let done = run("https://searchcode.com/codesearch?q=foo&p=1", |request| {
			requests.push(request.url.clone());
			Fetched::json(&json!({ "results": results, "total_results": 200, "nextpage": 2 }))
		})
		.unwrap();
		assert_eq!(requests, ["https://searchcode.com/api/codesearch_I/?q=foo&p=1"]);
		let md = &done.markdown;
		assert!(md.contains(
			"**Query:** `foo`\n**Page:** 1\n**Total Results:** 200\n**Result Count:** 11\n**Next \
			 Page:** 2\n\n## Results\n\n"
		));
		assert!(md.contains("### file0.rs\n\n**File:** file0.rs\n**Lines:** 1-11 (11 lines)\n**URL:** https://searchcode.com/codesearch/view/0\n"));
		assert!(md.contains("### file9.rs\n"));
		assert!(!md.contains("### file10.rs\n"));
		assert!(md.contains("\n_Only showing first 10 results._\n"));
		assert_eq!(done.title.as_deref(), Some("Searchcode Results"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://searchcode.com/about?q=foo", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.test/codesearch?q=foo", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://searchcode.com/codesearch/view/42", |_| Fetched::status(500)), None);
	}
}
