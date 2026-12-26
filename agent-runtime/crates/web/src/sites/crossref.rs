//! `CrossRef` (`doi.org/<doi>`): work metadata from the `CrossRef` API, with
//! the JATS abstract converted to Markdown.

use std::fmt::Write as _;

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, decode_lossy, fetch_json, host_is},
	html_to_markdown, segment, str_of,
};

pub const SITE: Site = Site { name: "crossref", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["doi.org", "dx.doi.org", "www.doi.org"]) {
		return None;
	}
	let doi = decode_lossy(url.path().trim_start_matches('/'));
	if doi.is_empty() {
		return None;
	}
	let api = format!("https://api.crossref.org/works/{}", segment(&doi));
	fetch_json(api, move |data, _| {
		let msg = data.get("message")?;
		let title = first_str(msg, "title").unwrap_or("CrossRef Record");
		let authors: Vec<_> = arr_of(msg, "author")
			.iter()
			.filter_map(|a| {
				str_of(a, "name").map(str::to_owned).or_else(|| {
					let p: Vec<_> = ["given", "family"]
						.into_iter()
						.filter_map(|k| str_of(a, k))
						.collect();
					(!p.is_empty()).then(|| p.join(" "))
				})
			})
			.collect();
		let published = ["published", "published-print", "published-online", "issued", "created"]
			.into_iter()
			.find_map(|k| fmt_date(msg.get(k)?));
		let abs = str_of(msg, "abstract")
			.map(|h| html_to_markdown(&jats_to_p(h), None))
			.filter(|m| !m.is_empty());
		let mut md = Md::new(title);
		md.list_kv("Authors", &authors)
			.kv(
				"Journal",
				first_str(msg, "container-title").or_else(|| first_str(msg, "short-container-title")),
			)
			.kv("Publisher", str_of(msg, "publisher"))
			.kv("Published", published)
			.kv_req("DOI", str_of(msg, "DOI").unwrap_or(&doi))
			.kv("Type", str_of(msg, "type").map(|k| k.replace('-', " ")))
			.hr_section("Abstract", Some(abs.as_deref().unwrap_or("No abstract available.")))
			.done("crossref", title, "Fetched via CrossRef API")
	})
}

fn first_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
	arr_of(val, key)
		.first()?
		.as_str()
		.map(str::trim)
		.filter(|s| !s.is_empty())
}

fn fmt_date(date: &Value) -> Option<String> {
	let parts = date.get("date-parts")?.as_array()?.first()?.as_array()?;
	let mut out = parts.first()?.as_u64()?.to_string();
	for p in parts.iter().skip(1).take(2) {
		if let Some(n) = p.as_u64() {
			let _ = write!(out, "-{n:02}");
		}
	}
	Some(out)
}

fn jats_to_p(html: &str) -> String {
	let mut out = String::with_capacity(html.len());
	let mut i = 0;
	while let Some(pos) = html[i..].find("jats:p") {
		let at = i + pos;
		let before = &html[..at];
		let closing = before.ends_with("</");
		if !closing && !before.ends_with('<') {
			out.push_str(&html[i..at + 6]);
			i = at + 6;
			continue;
		}
		let Some(end) = html[at..].find('>') else {
			break;
		};
		out.push_str(&html[i..at]);
		out.push_str(if closing { "</p>" } else { "<p>" });
		i = at + end + 1;
	}
	out.push_str(&html[i..]);
	out
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_doi_page_reads_the_work_with_its_abstract() {
		let work = json!({
			"message": {
				"title": ["Deep Learning"], "author": [{ "given": "Yann", "family": "LeCun" }, { "name": "Corinna Cortes" }],
				"container-title": ["Nature"], "publisher": "Springer", "published": { "date-parts": [[2015, 5, 27]] },
				"DOI": "10.1038/nature14539", "type": "journal-article",
				"abstract": "<jats:p>Networks with <jats:italic>many</jats:italic> layers.</jats:p>"
			}
		});
		let mut requests = Vec::new();
		let done = run("https://doi.org/10.1038/nature14539", |request| {
			requests.push(request.url.clone());
			Fetched::json(&work)
		})
		.unwrap();
		assert_eq!(requests, ["https://api.crossref.org/works/10.1038%2Fnature14539"]);
		assert_eq!(done.method, "crossref");
		assert_eq!(done.title.as_deref(), Some("Deep Learning"));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Deep Learning\n\n**Authors:** Yann LeCun, Corinna Cortes\n**Journal:** \
			 Nature\n**Publisher:** Springer\n**Published:** 2015-05-27\n**DOI:** \
			 10.1038/nature14539\n**Type:** journal article\n\n---\n\n## Abstract\n\n"
		));
		assert!(md.contains("Networks with"));
		assert!(!md.contains("jats:"));
	}

	#[test]
	fn an_encoded_doi_is_decoded_and_a_missing_abstract_is_named() {
		let work = json!({ "message": { "title": [], "issued": { "date-parts": [[2024]] } } });
		let mut requests = Vec::new();
		let done = run("https://dx.doi.org/10.1000%2Fsub", |request| {
			requests.push(request.url.clone());
			Fetched::json(&work)
		})
		.unwrap();
		assert_eq!(requests, ["https://api.crossref.org/works/10.1000%2Fsub"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# CrossRef Record\n\n**Published:** 2024\n**DOI:** 10.1000/sub\n\n---\n\n## \
			 Abstract\n\nNo abstract available.\n"
		));
		assert!(!md.contains("**Authors:**"));
	}

	#[test]
	fn other_hosts_and_api_failures_fall_through() {
		assert_eq!(run("https://example.test/10.1000/x", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://doi.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://doi.org/10.1000/x", |_| Fetched::status(404)), None);
	}
}
