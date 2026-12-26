//! Open VSX (`open-vsx.org/extension/<namespace>/<name>`): extension metadata
//! from the Open VSX API plus the README file it points at.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, f64_of, fetch, format_number,
	helpers::{Md, decode_lossy, fetch_json, host_segs},
	segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "open-vsx", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["open-vsx.org", "www.open-vsx.org"])?;
	let (ns, ext, ver) = match segs.as_slice() {
		["extension", ns, ext] => (decode_lossy(ns), decode_lossy(ext), None),
		["extension", ns, ext, v] => (decode_lossy(ns), decode_lossy(ext), Some(decode_lossy(v))),
		_ => return None,
	};
	let mut api = format!("https://open-vsx.org/api/{}/{}", segment(&ns), segment(&ext));
	if let Some(v) = &ver {
		api.push('/');
		api.push_str(&segment(v));
	}
	fetch_json(api, move |data, _| {
		let readme = data
			.get("files")
			.and_then(|f| str_of(f, "readme"))
			.map(str::to_owned);
		match readme {
			Some(url) => fetch(Fetch::get(url), move |reply, _| {
				finish(&data, &ns, &ext, ver.as_deref(), reply.body_text().as_deref())
			}),
			None => finish(&data, &ns, &ext, ver.as_deref(), None),
		}
	})
}

fn finish(
	data: &Value,
	ns: &str,
	ext: &str,
	ver: Option<&str>,
	readme: Option<&str>,
) -> Option<Action> {
	let title = str_of(data, "displayName")
		.or_else(|| str_of(data, "name"))
		.map_or_else(|| format!("{ns}/{ext}"), str::to_owned);
	let repo = match data.get("repository") {
		Some(Value::String(s)) => Some(s.as_str()),
		Some(v) => str_of(v, "url"),
		None => None,
	}
	.map(|u| u.strip_prefix("git+").unwrap_or(u))
	.map(|u| u.strip_suffix(".git").unwrap_or(u));
	let mut md = Md::new(&title);
	md.desc(str_of(data, "description"))
		.kv_req("Namespace", str_of(data, "namespace").unwrap_or(ns))
		.kv_req("Extension", str_of(data, "name").unwrap_or(ext))
		.row_sep(" | ", &[
			("Version", Some(str_of(data, "version").or(ver).unwrap_or("unknown"))),
			("License", str_of(data, "license")),
		])
		.kv("Downloads", u64_of(data, "downloadCount").map(|n| format_number(n as f64)));
	if let Some(r) = f64_of(data, "averageRating") {
		md.fmt(format_args!("**Rating:** {r}"));
		if let Some(c) = u64_of(data, "reviewCount") {
			md.fmt(format_args!(" ({c} reviews)"));
		}
		md.nl();
	}
	md.kv("Repository", repo)
		.kv("Homepage", str_of(data, "homepage"))
		.list_kv("Categories", &strs_of(data, "categories"))
		.hr_section("README", readme)
		.done("open-vsx", title, "Fetched via Open VSX API")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_extension_page_reads_the_api_and_its_readme() {
		let extension = json!({
			"name": "java", "namespace": "redhat", "version": "1.2.0", "displayName": "Language Support for Java",
			"description": "Java Linting", "downloadCount": 45_600, "averageRating": 4.5, "reviewCount": 12,
			"repository": { "url": "git+https://github.com/redhat-developer/vscode-java.git" },
			"license": "MIT", "categories": ["Programming Languages"], "homepage": "https://example.test/java",
			"files": { "readme": "https://open-vsx.org/api/redhat/java/1.2.0/file/README.md" }
		});
		let mut requests = Vec::new();
		let done = run("https://open-vsx.org/extension/redhat/java", |request| {
			requests.push(request.url.clone());
			if request
				.url
				.starts_with("https://open-vsx.org/api/redhat/java/1.2.0/file/")
			{
				Fetched::text("text/markdown", "# Java\n\nBody")
			} else {
				Fetched::json(&extension)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://open-vsx.org/api/redhat/java",
			"https://open-vsx.org/api/redhat/java/1.2.0/file/README.md"
		]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("open-vsx", Some("Language Support for Java"))
		);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Language Support for Java\n\nJava Linting\n\n**Namespace:** redhat\n**Extension:** \
			 java\n**Version:** 1.2.0 | **License:** MIT\n**Downloads:** 46K\n**Rating:** 4.5 (12 \
			 reviews)\n"
		));
		assert!(md.contains("**Repository:** https://github.com/redhat-developer/vscode-java\n**Homepage:** https://example.test/java\n**Categories:** Programming Languages\n"));
		assert!(md.ends_with("\n---\n\n## README\n\n# Java\n\nBody\n"));
	}

	#[test]
	fn a_pinned_version_and_missing_readme_are_handled() {
		let done = run("https://open-vsx.org/extension/redhat/java/1.2.0/", |request| {
			assert_eq!(request.url, "https://open-vsx.org/api/redhat/java/1.2.0");
			Fetched::json(&json!({ "name": "java", "namespace": "redhat", "version": "1.2.0" }))
		})
		.unwrap();
		let md = &done.markdown;
		assert!(md.starts_with(
			"# java\n\n**Namespace:** redhat\n**Extension:** java\n**Version:** 1.2.0\n"
		));
		assert!(!md.contains("## README"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://open-vsx.org/extension/redhat", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://open-vsx.org/extension/redhat/java", |_| Fetched::status(404)), None);
	}
}
