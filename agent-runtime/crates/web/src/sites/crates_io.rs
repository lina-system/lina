//! crates.io (`crates.io/crates/<name>`): crate metadata and recent versions
//! from the crates.io API, then the README from docs.rs when it has one.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch,
	helpers::{Md, count_str, fetch_json, host_segs},
	iso_date, segment, str_of, strs_of,
};

pub const SITE: Site = Site { name: "crates.io", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["crates.io", "www.crates.io"])?;
	let ["crates", name, ..] = segs.as_slice() else {
		return None;
	};
	if !name
		.bytes()
		.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
	{
		return None;
	}
	let name = (*name).to_owned();
	fetch_json(format!("https://crates.io/api/v1/crates/{name}"), move |data, _| {
		let krate = data.get("crate")?;
		let max_v = str_of(krate, "max_version")?;
		let mut md = summary(&name, krate, arr_of(&data, "versions"));
		let readme = format!("https://docs.rs/crate/{name}/{}/source/README.md", segment(max_v));
		fetch(Fetch::get(readme), move |reply, _| {
			if let Some(t) = reply.body_text()
				&& t.chars().nth(100).is_some()
				&& reply.content_type() != "text/html"
			{
				md.hr_section("README", Some(t));
			}
			md.done("crates.io", name, "Fetched via crates.io API")
		})
	})
}

fn summary(name: &str, krate: &Value, versions: &[Value]) -> Md {
	let mut md = Md::new(str_of(krate, "name").unwrap_or(name));
	let latest = versions.first();
	let repo = str_of(krate, "repository");
	md.desc(str_of(krate, "description"))
		.row(&[
			("Latest", Some(str_of(krate, "max_version").unwrap_or_default())),
			("License", latest.and_then(|v| str_of(v, "license"))),
			("MSRV", latest.and_then(|v| str_of(v, "rust_version"))),
		])
		.fmt(format_args!(
			"**Downloads:** {} total · {} recent\n\n",
			count_str(krate, "downloads"),
			count_str(krate, "recent_downloads")
		))
		.kv("Repository", repo)
		.kv("Homepage", str_of(krate, "homepage").filter(|h| Some(*h) != repo))
		.kv("Docs", str_of(krate, "documentation"))
		.list_kv("Keywords", &strs_of(krate, "keywords"))
		.list_kv("Categories", &strs_of(krate, "categories"));
	let recent: Vec<_> = versions
		.iter()
		.take(5)
		.map(|v| {
			format!(
				"**{}** ({}) - {} downloads",
				str_of(v, "num").unwrap_or("?"),
				str_of(v, "created_at")
					.and_then(iso_date)
					.unwrap_or("unknown date"),
				count_str(v, "downloads")
			)
		})
		.collect();
	md.bullets("Recent Versions", &recent);
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"crate": {
				"name": "serde", "description": "A serialization framework", "downloads": 456_789_012,
				"recent_downloads": 12_345, "max_version": "1.0.200",
				"repository": "https://github.com/serde-rs/serde", "homepage": "https://serde.rs",
				"documentation": "https://docs.rs/serde", "keywords": ["serde", "serialization"], "categories": []
			},
			"versions": [
				{ "num": "1.0.200", "downloads": 1_500, "created_at": "2024-04-30T12:00:00Z", "license": "MIT OR Apache-2.0", "rust_version": "1.31" },
				{ "num": "1.0.199", "downloads": 999, "created_at": "2024-04-20T12:00:00Z", "license": null }
			]
		})
	}

	#[test]
	fn a_crate_page_reads_the_api_and_the_readme() {
		let readme = format!(
			"# serde\n\n{}",
			"Serde is a framework for serializing data structures. ".repeat(4)
		);
		let mut requests = Vec::new();
		let done = run("https://crates.io/crates/serde/1.0.199", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://crates.io/api/") {
				Fetched::json(&api())
			} else {
				Fetched::text("text/plain", readme.clone())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://crates.io/api/v1/crates/serde",
			"https://docs.rs/crate/serde/1.0.200/source/README.md"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("crates.io", Some("serde")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# serde\n\nA serialization framework\n\n**Latest:** 1.0.200 · **License:** MIT OR \
			 Apache-2.0 · **MSRV:** 1.31\n**Downloads:** 457M total · 12K recent\n\n"
		));
		assert!(md.contains(
			"**Homepage:** https://serde.rs\n**Docs:** https://docs.rs/serde\n**Keywords:** serde, \
			 serialization\n\n## Recent Versions"
		));
		assert!(!md.contains("**Categories:**"));
		assert!(md.contains(
			"- **1.0.200** (2024-04-30) - 1.5K downloads\n- **1.0.199** (2024-04-20) - 999 \
			 downloads\n"
		));
		assert!(md.contains("\n---\n\n## README\n\n# serde\n\nSerde is a framework"));
	}

	#[test]
	fn an_html_or_missing_readme_is_left_out() {
		for readme in [Fetched::text("text/html", "<html>".repeat(40)), Fetched::status(404)] {
			let done = run("https://crates.io/crates/serde", |request| {
				if request.url.contains("/api/") {
					Fetched::json(&api())
				} else {
					readme.clone()
				}
			})
			.unwrap();
			assert!(!done.markdown.contains("## README"));
		}
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://crates.io/search?q=serde", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://crates.io/crates/serde", |_| Fetched::status(404)), None);
	}
}
