//! MDN (`developer.mozilla.org/docs/...`): the documentation page rendered
//! from its `index.json`, whose prose, code, definition lists and tables
//! become Markdown.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, arr_of,
	helpers::{fetch_json, flag},
	html_to_markdown, str_of,
};

pub const SITE: Site = Site { name: "mdn", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("developer.mozilla.org") || !url.path().contains("/docs/") {
		return None;
	}
	let target = url.as_str().trim_end_matches('/');
	fetch_json(format!("{target}/index.json"), |data, _| {
		let doc = data.get("doc")?;
		let title = str_of(doc, "title")?;
		let mut parts = vec![format!("# {title}")];
		if let Some(s) = str_of(doc, "summary") {
			parts.push(html_to_markdown(s, None).trim().to_owned());
		}
		let body = arr_of(doc, "body");
		if !body.is_empty() {
			parts.push(body_markdown(body));
		}
		Done::new(parts.join("\n\n"), "mdn").title(title).finish()
	})
}

fn md_html(s: &str) -> String {
	html_to_markdown(s, None).trim().to_owned()
}

fn body_markdown(sections: &[Value]) -> String {
	let mut parts = Vec::new();
	for sec in sections {
		let Some(kind) = str_of(sec, "type") else {
			continue;
		};
		let val = &sec["value"];
		match kind {
			"prose" => {
				if let Some(content) = str_of(val, "content") {
					let md = md_html(content);
					match str_of(val, "title") {
						Some(t) => parts
							.push(format!("{} {t}\n\n{md}", if flag(val, "isH3") { "###" } else { "##" })),
						None => parts.push(md),
					}
				}
			},
			"browser_compatibility" => {
				if let Some(t) = str_of(val, "title") {
					parts.push(format!("## {t}\n\n(See browser compatibility data at MDN)"));
				}
			},
			"specifications" => {
				if let Some(t) = str_of(val, "title") {
					parts.push(format!("## {t}\n\n(See specifications at MDN)"));
				}
			},
			"code_example" => {
				if let Some(t) = str_of(val, "title") {
					parts.push(format!("### {t}"));
				}
				if let Some(code) = str_of(val, "code") {
					parts
						.push(format!("```{}\n{code}\n```", str_of(val, "language").unwrap_or_default()));
				}
			},
			"definition_list" => {
				for item in arr_of(val, "items") {
					parts.push(format!("**{}**", str_of(item, "term").unwrap_or_default()));
					parts.push(md_html(str_of(item, "description").unwrap_or_default()));
				}
			},
			"table" => {
				if let Some((hdr, rest)) = arr_of(val, "rows").split_first() {
					let row = |r: &Value| {
						let cells: Vec<_> = r
							.as_array()
							.into_iter()
							.flatten()
							.map(|c| md_html(c.as_str().unwrap_or_default()))
							.collect();
						(cells.len(), format!("| {} |", cells.join(" | ")))
					};
					let (n, h) = row(hdr);
					parts.push(h);
					parts.push(format!("| {} |", vec!["---"; n].join(" | ")));
					parts.extend(rest.iter().map(|r| row(r).1));
				}
			},
			_ => {},
		}
	}
	parts.join("\n\n")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_docs_page_renders_its_sections() {
		let mut requests = Vec::new();
		let done = run(
			"https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array/map",
			|request| {
				requests.push(request.url.clone());
				Fetched::json(&json!({ "doc": {
					"title": "Array.prototype.map()",
					"summary": "Creates a new array.",
					"mdn_url": "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array/map",
					"body": [
						{ "type": "prose", "value": { "title": "Syntax", "content": "<p>map(callback)</p>" } },
						{ "type": "code_example", "value": { "title": "Example", "code": "[1,2].map(n => n * 2)", "language": "js" } },
						{ "type": "browser_compatibility", "value": { "title": "Browser compatibility" } },
						{ "type": "specifications", "value": { "title": "Specifications" } },
						{ "type": "definition_list", "value": { "items": [{ "term": "callback", "description": "A function" }] } },
						{ "type": "table", "value": { "rows": [["a", "b"], ["1", "2"]] } },
						{ "type": "unknown", "value": {} }
					]
				} }))
			},
		)
		.unwrap();
		assert_eq!(requests, [
			"https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array/map/index.json"
		]);
		assert_eq!(done.method, "mdn");
		assert_eq!(done.title.as_deref(), Some("Array.prototype.map()"));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Array.prototype.map()\n\nCreates a new array.\n\n## Syntax\n\nmap(callback)\n\n### \
			 Example\n\n```js\n[1,2].map(n => n * 2)\n```"
		));
		assert!(md.contains("## Browser compatibility\n\n(See browser compatibility data at MDN)"));
		assert!(md.contains("## Specifications\n\n(See specifications at MDN)"));
		assert!(md.contains("**callback**\n\nA function"));
		assert!(md.contains("| a | b |\n\n| --- | --- |\n\n| 1 | 2 |"));
		assert!(done.notes.is_empty());
	}

	#[test]
	fn a_trailing_slash_and_a_missing_mdn_url_are_handled() {
		let done = run("https://developer.mozilla.org/en-US/docs/Web/CSS/color/", |_| {
			Fetched::json(&json!({ "doc": { "title": "color", "body": [] } }))
		})
		.unwrap();
		assert_eq!(done.markdown, "# color");
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://example.test/en-US/docs/x", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://developer.mozilla.org/en-US/", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://developer.mozilla.org/en-US/docs/Web/CSS/color", |_| Fetched::status(404)),
			None
		);
	}
}
