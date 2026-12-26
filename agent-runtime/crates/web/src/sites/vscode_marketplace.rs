//! VS Code Marketplace (`marketplace.visualstudio.com/items?itemName=…`):
//! extension metadata from the gallery `extensionquery` API.

use std::collections::HashMap;

use serde_json::{Value, json};
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, arr_of, fetch, format_number,
	helpers::{Md, decode_lossy, host_is, query_param, raw_strs},
	str_of,
};

pub const SITE: Site = Site { name: "vscode-marketplace", open };

const API: &str = "https://marketplace.visualstudio.com/_apis/public/gallery/extensionquery";
const ACCEPT: &str = "application/json;api-version=7.2-preview.1";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["marketplace.visualstudio.com", "www.marketplace.visualstudio.com"])
		|| !url.path().starts_with("/items")
	{
		return None;
	}
	let item = decode_lossy(&query_param(url, "itemName")?);
	if !item.contains('.') {
		return None;
	}
	let payload = json!({
		"filters": [{ "criteria": [{ "filterType": 7, "value": item }] }],
		"flags": 950
	});
	let mut req = Fetch::post_json(API, &payload);
	req.headers.retain(|(k, _)| k != "Accept");
	fetch(req.header("Accept", ACCEPT), move |reply, _| {
		let data = reply.json_value()?;
		let ext = data.pointer("/results/0/extensions/0")?;
		let (pub_url, ext_url) = item.split_once('.')?;
		let publisher = ext.get("publisher");
		let pub_name = publisher
			.and_then(|p| p["publisherName"].as_str())
			.unwrap_or(pub_url);
		let ext_name = ext["extensionName"].as_str().unwrap_or(ext_url);
		let display = ext["displayName"].as_str().unwrap_or(ext_name);
		let desc = ext["shortDescription"]
			.as_str()
			.or_else(|| ext["description"].as_str())
			.filter(|s| !s.is_empty());
		let pub_label = match publisher.and_then(|p| p["displayName"].as_str()) {
			Some(d) if !d.is_empty() && d != pub_name => format!("{d} ({pub_name})"),
			Some(d) => d.to_owned(),
			None => pub_name.to_owned(),
		};
		let versions = arr_of(ext, "versions");
		let stats: HashMap<_, _> = arr_of(ext, "statistics")
			.iter()
			.filter_map(|s| {
				let k = s["statisticName"].as_str()?.trim().to_ascii_lowercase();
				(!k.is_empty()).then_some((k, s["value"].as_f64()?))
			})
			.collect();
		let repo = versions
			.first()
			.and_then(|v| repo_link(arr_of(v, "properties")))
			.or_else(|| repo_link(arr_of(ext, "properties")));
		let mut md = Md::new(display);
		md.desc(desc)
			.kv_req("Identifier", format_args!("{pub_name}.{ext_name}"))
			.kv("Publisher", (!pub_label.is_empty()).then_some(pub_label))
			.kv("Version", versions.first().and_then(|v| str_of(v, "version")))
			.kv(
				"Installs",
				stats
					.get("install")
					.or_else(|| stats.get("installs"))
					.copied()
					.map(format_number),
			)
			.kv(
				"Rating",
				format_rating(stats.get("averagerating").copied(), stats.get("ratingcount").copied()),
			)
			.list_kv("Categories", &raw_strs(ext, "categories"))
			.list_kv("Tags", &raw_strs(ext, "tags"))
			.kv("Repository", repo);
		Done::new(md.finish(), "vscode-marketplace")
			.note("Fetched via VS Code Marketplace API")
			.finish()
	})
}

fn format_rating(avg: Option<f64>, count: Option<f64>) -> Option<String> {
	let avg = avg.map(|a| {
		let s = format!("{a:.2}");
		s.trim_end_matches('0').trim_end_matches('.').to_owned()
	});
	match (avg, count) {
		(Some(a), Some(c)) => Some(format!("{a} ({} ratings)", format_number(c))),
		(Some(a), None) => Some(a),
		(None, Some(c)) => Some(format!("{} ratings", format_number(c))),
		_ => None,
	}
}

fn repo_link(props: &[Value]) -> Option<&str> {
	let pairs: Vec<_> = props
		.iter()
		.filter_map(|p| {
			let (k, v) = (p["key"].as_str()?.trim(), p["value"].as_str()?.trim());
			(!k.is_empty() && v.starts_with("http")).then_some((k.to_ascii_lowercase(), v))
		})
		.collect();
	pairs
		.iter()
		.find(|(k, _)| k.contains("links.source") || k.contains("repository"))
		.or_else(|| {
			pairs
				.iter()
				.find(|(k, _)| k == "source" || k.ends_with(".source"))
		})
		.map(|&(_, v)| v)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	fn gallery() -> Value {
		json!({ "results": [{ "extensions": [{
			"extensionName": "python", "displayName": "Python", "shortDescription": "IntelliSense, linting and debugging",
			"publisher": { "publisherName": "ms-python", "displayName": "Microsoft" },
			"versions": [{ "version": "2024.1.0", "properties": [
				{ "key": "Microsoft.VisualStudio.Services.Links.Source", "value": "https://github.com/microsoft/vscode-python" }
			] }],
			"statistics": [
				{ "statisticName": "install", "value": 123_456_789 },
				{ "statisticName": "averagerating", "value": 4.5 },
				{ "statisticName": "ratingCount", "value": 1_234 }
			],
			"categories": ["Programming Languages"], "tags": ["python", "python3"]
		}] }] })
	}

	#[test]
	fn an_item_queries_the_gallery_api() {
		let mut seen = None;
		let done =
			run("https://marketplace.visualstudio.com/items?itemName=ms-python.python", |request| {
				seen = Some(request.clone());
				Fetched::json(&gallery())
			})
			.unwrap();
		let request = seen.unwrap();
		assert_eq!(request.method, "POST");
		assert_eq!(request.url, API);
		let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
		assert_eq!(
			body.pointer("/filters/0/criteria/0").unwrap(),
			&json!({ "filterType": 7, "value": "ms-python.python" })
		);
		let accept = request
			.headers
			.iter()
			.find(|header| header.0 == "Accept")
			.unwrap();
		assert_eq!(accept.1, ACCEPT);

		assert_eq!(done.method, "vscode-marketplace");
		assert!(done.markdown.starts_with(
			"# Python\n\nIntelliSense, linting and debugging\n\n**Identifier:** ms-python.python\n**Publisher:** Microsoft (ms-python)\n**Version:** 2024.1.0\n**Installs:** 123M\n**Rating:** 4.5 (1.2K ratings)\n**Categories:** Programming Languages\n**Tags:** python, python3\n**Repository:** https://github.com/microsoft/vscode-python\n"
		));
	}

	#[test]
	fn other_urls_and_api_failures_fall_through() {
		for url in [
			"https://marketplace.visualstudio.com/items?itemName=python",
			"https://marketplace.visualstudio.com/search?itemName=ms-python.python",
			"https://example.com/items?itemName=ms-python.python",
		] {
			assert_eq!(run(url, |_| panic!("no fetch expected")), None);
		}
		assert_eq!(
			run("https://marketplace.visualstudio.com/items?itemName=ms-python.python", |_| {
				Fetched::json(&json!({ "results": [] }))
			}),
			None
		);
		assert_eq!(
			run("https://marketplace.visualstudio.com/items?itemName=ms-python.python", |_| {
				Fetched::status(500)
			}),
			None
		);
	}
}
