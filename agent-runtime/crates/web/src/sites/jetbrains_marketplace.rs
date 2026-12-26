//! `JetBrains` Marketplace (`plugins.jetbrains.com/plugin/<id>`): plugin
//! metadata plus the newest update from the marketplace API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, f64_of, fetch, format_number,
	helpers::{Md, field_strs},
	html_to_markdown, str_of,
};

pub const SITE: Site = Site { name: "jetbrains-marketplace", open };

const API: &str = "https://plugins.jetbrains.com/api/plugins";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "plugins.jetbrains.com" {
		return None;
	}
	let rest = url.path().strip_prefix("/plugin/")?;
	let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
	if digits == 0 {
		return None;
	}
	let tail = &rest.as_bytes()[digits..];
	if !matches!(tail.first(), None | Some(b'/'))
		&& (tail.first() != Some(&b'-') || tail.get(1).is_none_or(|b| *b == b'/'))
	{
		return None;
	}
	let id = rest[..digits].to_owned();
	fetch(Fetch::get(format!("{API}/{id}")), move |reply, _| {
		let plugin = reply.json_value()?;
		fetch(Fetch::get(format!("{API}/{id}/updates?size=1")), move |reply, _| {
			let updates = reply.json_value()?;
			build(&plugin, updates.as_array().and_then(|a| a.first()), &id)
		})
	})
}

fn build(plugin: &Value, update: Option<&Value>, id: &str) -> Option<Action> {
	let name = str_of(plugin, "name")?;
	let mut md = Md::new(name);
	let desc = plugin["description"]
		.as_str()
		.or_else(|| plugin["preview"].as_str())
		.unwrap_or("");
	if !desc.is_empty() {
		md.desc(Some(html_to_markdown(desc, None).trim()));
	}
	let vendor = plugin
		.get("vendor")
		.and_then(|v| str_of(v, "name").or_else(|| str_of(v, "publicName")));
	md.kv_req("Plugin ID", id)
		.kv("Vendor", vendor)
		.kv("Downloads", f64_of(plugin, "downloads").map(format_number));
	let count = f64_of(plugin, "ratingCount");
	let (rating, votes) = match plugin.get("rating") {
		Some(Value::Number(n)) => (n.as_f64(), count),
		Some(r @ Value::Object(_)) => (
			["rating", "value", "score"]
				.into_iter()
				.find_map(|k| f64_of(r, k)),
			["votes", "totalVotes", "count"]
				.into_iter()
				.find_map(|k| f64_of(r, k))
				.or(count),
		),
		_ => (None, count),
	};
	if let Some(r) = rating {
		md.fmt(format_args!("**Rating:** {r:.2}"));
		if let Some(v) = votes {
			md.fmt(format_args!(" ({} votes)", format_number(v)));
		}
		md.nl();
	}
	md.list_kv("Tags", &field_strs(plugin, "tags", "name"));
	if let Some(u) = update {
		let compat = str_of(u, "sinceUntil").map(str::to_owned).or_else(|| {
			match (str_of(u, "since"), str_of(u, "until")) {
				(Some(s), Some(t)) => Some(format!("{s} - {t}")),
				(Some(s), None) => Some(format!("{s}+")),
				_ => None,
			}
		});
		md.h2("Latest Release")
			.kv("Version", str_of(u, "version"))
			.kv("Channel", str_of(u, "channel"))
			.kv("Build Compatibility", compat)
			.kv("Release Downloads", f64_of(u, "downloads").map(format_number));
		if let Some(map) = u
			.get("compatibleVersions")
			.and_then(Value::as_object)
			.filter(|m| !m.is_empty())
		{
			let mut entries: Vec<_> = map
				.iter()
				.map(|(p, v)| {
					format!("{p}: {}", v.as_str().map_or_else(|| v.to_string(), str::to_owned))
				})
				.collect();
			entries.sort();
			md.bullets("IDE Compatibility", &entries);
		}
	}
	md.done("jetbrains-marketplace", name, "Fetched via JetBrains Marketplace API")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_plugin_page_reads_metadata_and_the_latest_update() {
		let mut requests = Vec::new();
		let done = run("https://plugins.jetbrains.com/plugin/12345-rust", |request| {
			requests.push(request.url.clone());
			if request.url.ends_with("/updates?size=1") {
				Fetched::json(&json!([{
					"version": "2.0.1", "channel": "Stable", "sinceUntil": "223-241", "downloads": 5_000,
					"compatibleVersions": { "IU": "2023.1", "IC": "2023.1" }
				}]))
			} else {
				Fetched::json(&json!({
					"id": 12_345, "name": "Rust", "description": "A fantastic plugin", "preview": "ignored",
					"vendor": { "name": "JetBrains s.r.o.", "publicName": "JetBrains" }, "downloads": 1_200_000,
					"rating": { "rating": 4.5, "votes": 1_200 }, "tags": [{ "name": "rust" }, { "name": "ide" }]
				}))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://plugins.jetbrains.com/api/plugins/12345",
			"https://plugins.jetbrains.com/api/plugins/12345/updates?size=1"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("jetbrains-marketplace", Some("Rust")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Rust\n\nA fantastic plugin\n\n**Plugin ID:** 12345\n**Vendor:** JetBrains s.r.o.\n"
		));
		assert!(
			md.contains("**Downloads:** 1.2M\n**Rating:** 4.50 (1.2K votes)\n**Tags:** rust, ide\n")
		);
		assert!(md.contains("\n## Latest Release\n\n**Version:** 2.0.1\n**Channel:** Stable\n"));
		assert!(md.contains("**Build Compatibility:** 223-241\n**Release Downloads:** 5K\n"));
		assert!(md.ends_with("\n## IDE Compatibility\n\n- IC: 2023.1\n- IU: 2023.1\n"));
		assert_eq!(done.notes, ["Fetched via JetBrains Marketplace API"]);
	}

	#[test]
	fn a_numeric_rating_and_a_since_only_update_still_render() {
		let done = run("https://plugins.jetbrains.com/plugin/7", |request| {
			if request.url.ends_with("/updates?size=1") {
				Fetched::json(&json!([{ "version": "1.0", "since": "223" }]))
			} else {
				Fetched::json(
					&json!({ "name": "Minimal", "preview": "Preview text", "rating": 4, "ratingCount": 10 }),
				)
			}
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("Minimal"));
		assert!(done.markdown.starts_with(
			"# Minimal\n\nPreview text\n\n**Plugin ID:** 7\n**Rating:** 4.00 (10 votes)\n"
		));
		assert!(done.markdown.contains("**Build Compatibility:** 223+"));
		assert!(!done.markdown.contains("**Downloads:**"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://plugins.jetbrains.com/about", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://plugins.jetbrains.com/plugin/12345", |_| Fetched::status(503)), None);
	}
}
