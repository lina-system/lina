//! W3C specifications (`www.w3.org/TR/…`): specification metadata and the
//! latest version from the W3C API, plus the editor list when the API links
//! one.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{Md, decode_lossy, fetch_json, field_strs, host_segs, is_digits},
	html_to_markdown, segment, str_of,
};

pub const SITE: Site = Site { name: "w3c", open };

const API: &str = "https://api.w3.org/specifications";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["www.w3.org", "w3.org"])?;
	let is_year = |s: &str| s.len() == 4 && is_digits(s);
	let shortname = match segs.as_slice() {
		["TR", s] if !is_year(s) => decode_lossy(s),
		["TR", yr, ver, ..] if is_year(yr) => {
			let word = ver.bytes().take_while(u8::is_ascii_alphabetic).count();
			if word == 0 || ver.as_bytes().get(word) != Some(&b'-') {
				return None;
			}
			let rest = &ver[word + 1..];
			let (mid, tail) = rest.split_at(rest.len().checked_sub(9)?);
			if mid.is_empty() || !tail.starts_with('-') || !is_digits(&tail[1..]) {
				return None;
			}
			decode_lossy(mid)
		},
		_ => return None,
	};
	let spec_url = format!("{API}/{}", segment(&shortname));
	let latest_url = format!("{spec_url}/versions/latest");
	fetch_json(spec_url, move |spec, _| {
		fetch_json(latest_url, move |latest, _| {
			let name = str_of(&spec, "shortname").unwrap_or(&shortname).to_owned();
			let title = str_of(&spec, "title").map(str::to_owned);
			let abs = str_of(&spec, "description")
				.or_else(|| str_of(&spec, "abstract"))
				.map(|d| html_to_markdown(d, None).trim().to_owned())
				.filter(|s| !s.is_empty());
			let latest_ver = str_of(&latest, "uri")
				.or_else(|| str_of(&latest, "shortlink"))
				.or_else(|| str_of(&spec, "shortlink"))
				.map(str::to_owned);
			let status = str_of(&latest, "status").map(str::to_owned);
			let history = link(&spec, "version-history").map(str::to_owned);
			let editors_url = link(&latest, "editors").map(str::to_owned);
			let finish = move |editors: Vec<String>| {
				let mut md = Md::new(title.as_deref().unwrap_or(&name));
				if let Some(a) = abs {
					md.fmt(format_args!("## Abstract\n\n{a}\n\n"));
				}
				md.raw("## Metadata\n\n").kv_req("Shortname", &name);
				if let Some(st) = status {
					let l = st.to_ascii_lowercase();
					let code = [
						("working draft", "WD"),
						("candidate recommendation", "CR"),
						("proposed recommendation", "PR"),
						("recommendation", "REC"),
					]
					.into_iter()
					.find_map(|(needle, c)| l.contains(needle).then_some(c));
					match code {
						Some(c) => md.kv_req("Status", format_args!("{c} ({st})")),
						None => md.kv_req("Status", st),
					};
				}
				md.list_kv("Editors", &editors)
					.kv("Latest Version", latest_ver.as_deref())
					.kv("History", history);
				let mut done = Done::new(md.finish(), "w3c-api").note("Fetched via W3C API");
				done.url = latest_ver;
				done.finish()
			};
			match editors_url {
				Some(u) => fetch(Fetch::get(u), move |reply, _| {
					let names = reply
						.json_value()
						.and_then(|p| {
							Some(
								field_strs(p.get("_links")?, "editors", "title")
									.into_iter()
									.map(str::to_owned)
									.collect(),
							)
						})
						.unwrap_or_default();
					finish(names)
				}),
				None => finish(Vec::new()),
			}
		})
	})
}

fn link<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
	payload.pointer(&format!("/_links/{key}/href"))?.as_str()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_versioned_tr_url_reads_spec_latest_and_editors() {
		let mut requests = Vec::new();
		let done = run("https://www.w3.org/TR/2024/PR-webdriver2-20240928/", |request| {
			requests.push(request.url.clone());
			match request.url.as_str() {
				"https://api.w3.org/specifications/webdriver2" => Fetched::json(&json!({
					"title": "WebDriver", "shortname": "webdriver2",
					"description": "<p>WebDriver is a remote control interface.</p>",
					"shortlink": "https://www.w3.org/TR/webdriver2/",
					"_links": { "version-history": { "href": "https://api.w3.org/specifications/webdriver2/versions" } }
				})),
				"https://api.w3.org/specifications/webdriver2/versions/latest" => Fetched::json(&json!({
					"uri": "https://www.w3.org/TR/webdriver2/", "status": "Candidate Recommendation",
					"_links": { "editors": { "href": "https://api.w3.org/specifications/webdriver2/versions/latest/editors" } }
				})),
				_ => Fetched::json(&json!({ "_links": { "editors": [{ "title": "Simon Stewart" }, { "title": "David Burns" }] } })),
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://api.w3.org/specifications/webdriver2",
			"https://api.w3.org/specifications/webdriver2/versions/latest",
			"https://api.w3.org/specifications/webdriver2/versions/latest/editors"
		]);
		assert_eq!(done.method, "w3c-api");
		assert_eq!(done.url.as_deref(), Some("https://www.w3.org/TR/webdriver2/"));
		assert_eq!(done.notes, ["Fetched via W3C API"]);
		assert!(
			done
				.markdown
				.starts_with("# WebDriver\n\n## Abstract\n\nWebDriver is a remote control interface."),
			"{}",
			done.markdown
		);
		assert!(
			done.markdown.ends_with("## Metadata\n\n**Shortname:** webdriver2\n**Status:** CR (Candidate Recommendation)\n**Editors:** Simon Stewart, David Burns\n**Latest Version:** https://www.w3.org/TR/webdriver2/\n**History:** https://api.w3.org/specifications/webdriver2/versions\n"),
			"{}",
			done.markdown
		);
	}

	#[test]
	fn a_bare_shortname_and_an_editorless_spec_are_its_own() {
		let done = run("https://w3.org/TR/dpub-aam/", |request| {
			if request.url.ends_with("/versions/latest") {
				return Fetched::json(&json!({ "status": "Working Draft" }));
			}
			Fetched::json(&json!({ "title": "DPub AAM" }))
		})
		.unwrap();
		assert_eq!(
			done.markdown,
			"# DPub AAM\n\n## Metadata\n\n**Shortname:** dpub-aam\n**Status:** WD (Working Draft)\n"
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://www.w3.org/TR/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.com/TR/dpub-aam", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://www.w3.org/TR/dpub-aam/", |_| Fetched::status(404)), None);
	}
}
