//! pub.dev (`pub.dev/packages/<name>`): package metadata, metrics, SDK
//! constraints and dependencies from the pub.dev API, then the rendered README
//! from the package's version page. Subpages (changelog, versions, example) are
//! left to the generic reader.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, f64_of, fetch, format_number,
	helpers::{Md, decode_lossy, fetch_json, host_segs},
	html_to_markdown, segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "pub.dev", open };

const MAX_DEPS: usize = 20;
static MD_BODY: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r#"(?is)<div[^>]*class="[^"]*markdown-body[^"]*"[^>]*>(.*?)</div>"#).unwrap()
});

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["pub.dev", "www.pub.dev"])?;
	let ["packages", raw] = segs.as_slice() else {
		return None;
	};
	let name = decode_lossy(raw);
	if name.is_empty() {
		return None;
	}
	fetch_json(format!("https://pub.dev/api/packages/{}", segment(&name)), move |data, _| {
		let latest = data.get("latest")?;
		let pubspec = latest.get("pubspec")?;
		let ver = str_of(latest, "version").unwrap_or_default();
		let title = str_of(&data, "name").unwrap_or(&name).to_owned();
		let mut md = summary(&data, pubspec, ver);
		let readme_url =
			format!("https://pub.dev/packages/{}/versions/{}/readme", segment(&name), segment(ver));
		fetch(Fetch::get(readme_url), move |reply, _| {
			if let Some(html) = reply.body_text()
				&& let Some(cap) = MD_BODY.captures(&html)
			{
				let readme = html_to_markdown(&cap[1], None);
				let readme = readme.trim();
				if readme.chars().nth(100).is_some() {
					md.section("README", Some(readme));
				}
			}
			md.done("pub.dev", title, "Fetched via pub.dev API")
		})
	})
}

fn summary(data: &Value, pubspec: &Value, ver: &str) -> Md {
	let mut md = Md::new(str_of(data, "name").unwrap_or_default());
	md.desc(str_of(pubspec, "description"))
		.row(&[("Latest", Some(ver)), ("Publisher", str_of(data, "publisherId"))]);
	if let Some(score) = data.pointer("/metrics/score").filter(|s| !s.is_null()) {
		if let Some(likes) = u64_of(score, "likeCount") {
			md.fmt(format_args!("**Likes:** {}", format_number(likes as f64)));
		}
		if let (Some(p), Some(m)) = (u64_of(score, "grantedPoints"), u64_of(score, "maxPoints")) {
			md.fmt(format_args!(" · **Pub Points:** {p}/{m}"));
		}
		if let Some(pop) = f64_of(score, "popularityScore") {
			md.fmt(format_args!(" · **Popularity:** {}%", (pop * 100.0).round() as i64));
		}
		md.nl();
	}
	md.nl().kvs(pubspec, &[
		("Homepage", "homepage"),
		("Repository", "repository"),
		("Documentation", "documentation"),
	]);
	if let Some(env) = pubspec
		.get("environment")
		.and_then(Value::as_object)
		.filter(|m| !m.is_empty())
	{
		let sdk: Vec<_> = env
			.iter()
			.map(|(k, v)| format!("{k}: {}", v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
			.collect();
		md.list_kv("SDK", &sdk);
	}
	md.nl();
	if let Some(deps) = pubspec
		.get("dependencies")
		.and_then(Value::as_object)
		.filter(|m| !m.is_empty())
	{
		md.fmt(format_args!("## Dependencies ({})\n\n", deps.len()));
		for (dep, c) in deps.iter().take(MAX_DEPS) {
			let txt = match c {
				Value::String(s) => s.as_str(),
				Value::Null | Value::Object(_) | Value::Array(_) => "complex",
				_ => "",
			};
			if txt.is_empty() {
				md.fmt(format_args!("- {dep}\n"));
			} else {
				md.fmt(format_args!("- {dep}: {txt}\n"));
			}
		}
		if deps.len() > MAX_DEPS {
			md.fmt(format_args!("\n[…{} dependencies elided…]\n", deps.len() - MAX_DEPS));
		}
		md.nl();
	}
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"name": "http",
			"latest": {
				"version": "1.2.0",
				"pubspec": {
					"description": "A composable HTTP client.",
					"homepage": "https://github.com/dart-lang/http",
					"repository": "https://github.com/dart-lang/http",
					"environment": { "sdk": ">=3.0.0 <4.0.0" },
					"dependencies": { "async": "^2.11.0", "meta": "^1.9.0" },
					"dev_dependencies": { "test": "^1.24.0" }
				}
			},
			"publisherId": "dart.dev",
			"metrics": { "score": { "likeCount": 3_400, "grantedPoints": 120, "maxPoints": 130, "popularityScore": 0.987 } }
		})
	}

	#[test]
	fn a_package_page_reads_the_api_and_the_readme() {
		let readme = format!(
			"<div class=\"markdown-body\"><h1>http</h1><p>{}</p></div>",
			"Real README prose. ".repeat(8)
		);
		let mut requests = Vec::new();
		let done = run("https://pub.dev/packages/http", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://pub.dev/api/") {
				Fetched::json(&api())
			} else {
				Fetched::text("text/html", readme.clone())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://pub.dev/api/packages/http",
			"https://pub.dev/packages/http/versions/1.2.0/readme"
		]);
		assert_eq!(done.method, "pub.dev");
		assert_eq!(done.title.as_deref(), Some("http"));
		assert_eq!(done.notes, ["Fetched via pub.dev API"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# http\n\nA composable HTTP client.\n\n**Latest:** 1.2.0 · **Publisher:** dart.dev\n\
			 **Likes:** 3.4K · **Pub Points:** 120/130 · **Popularity:** 99%\n\n\
			 **Homepage:** https://github.com/dart-lang/http\n**Repository:** https://github.com/dart-lang/http\n\
			 **SDK:** sdk: >=3.0.0 <4.0.0\n\n## Dependencies (2)\n\n- async: ^2.11.0\n- meta: ^1.9.0\n\n"
		));
		assert!(md.contains("## README\n\n"));
		assert!(md.contains("# http"));
		assert!(md.contains("Real README prose."));
	}

	#[test]
	fn an_absent_score_is_skipped_and_subpages_decline() {
		let done = run("https://www.pub.dev/packages/http/", |_| {
			Fetched::json(&json!({ "name": "http", "latest": { "version": "1.2.0", "pubspec": { "dependencies": { "async": "^2.11.0" } } } }))
		})
		.unwrap();
		assert!(done.markdown.starts_with(
			"# http\n\n**Latest:** 1.2.0\n\n\n## Dependencies (1)\n\n- async: ^2.11.0\n\n"
		));
		assert!(!done.markdown.contains("**Likes:**"));

		assert_eq!(
			run("https://pub.dev/packages/http/changelog", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://example.com/packages/http", |_| panic!("no fetch expected")), None);
	}

	#[test]
	fn api_failures_fall_through() {
		assert_eq!(run("https://pub.dev/packages/http", |_| Fetched::status(500)), None);
	}

	#[test]
	fn a_short_or_missing_readme_is_left_out() {
		let done = run("https://pub.dev/packages/http", |request| {
			if request.url.starts_with("https://pub.dev/api/") {
				Fetched::json(&api())
			} else {
				Fetched::text("text/html", "<div class=\"markdown-body\"><p>Hi.</p></div>")
			}
		})
		.unwrap();
		assert!(!done.markdown.contains("## README"));
	}
}
