//! npm (`npmjs.com`): the latest manifest from the registry plus last-week
//! download counts from the downloads API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch, format_number,
	helpers::{Md, decode_lossy, fetch_json, field_strs, host_is, strip_prefix_icase},
	segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "npm", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["www.npmjs.com", "npmjs.com"]) {
		return None;
	}
	let rest = strip_prefix_icase(url.path(), "/package/")?;
	let mut parts = rest.split('/');
	let first = parts.next().filter(|s| !s.is_empty())?;
	let raw = match first.strip_prefix('@') {
		Some(s) if !s.is_empty() => parts
			.next()
			.filter(|p| !p.is_empty())
			.map_or_else(|| first.to_owned(), |p| format!("@{s}/{p}")),
		_ => first.to_owned(),
	};
	let pkg = decode_lossy(&raw);
	fetch_json(format!("https://registry.npmjs.org/{pkg}/latest"), move |data, _| {
		let dl = format!("https://api.npmjs.org/downloads/point/last-week/{}", segment(&pkg));
		fetch(Fetch::get(dl).accept_json(), move |reply, _| {
			let weekly = reply.json_value().and_then(|d| u64_of(&d, "downloads"));
			let title = str_of(&data, "name").unwrap_or(&pkg).to_owned();
			render(&data, &pkg, weekly).done("npm", title, "Fetched via npm registry")
		})
	})
}

fn render(pkg: &Value, fallback: &str, weekly: Option<u64>) -> Md {
	let lic = match pkg.get("license") {
		Some(Value::String(s)) => (!s.is_empty()).then_some(s.as_str()),
		Some(v) => str_of(v, "type"),
		None => None,
	};
	let repo = match pkg.get("repository") {
		Some(Value::String(s)) => Some(s.as_str()),
		Some(v) => str_of(v, "url"),
		None => None,
	}
	.map(|u| u.strip_prefix("git+").unwrap_or(u))
	.map(|u| u.strip_suffix(".git").unwrap_or(u));
	let mut md = Md::new(str_of(pkg, "name").unwrap_or(fallback));
	md.desc(str_of(pkg, "description"))
		.row(&[("Latest", Some(str_of(pkg, "version").unwrap_or("unknown"))), ("License", lic)])
		.kv("Weekly Downloads", weekly.map(|n| format_number(n as f64)))
		.nl()
		.kv("Homepage", str_of(pkg, "homepage"))
		.kv("Repository", repo)
		.list_kv("Keywords", &strs_of(pkg, "keywords"))
		.list_kv("Maintainers", &field_strs(pkg, "maintainers", "name"));
	if let Some(deps) = pkg
		.get("dependencies")
		.and_then(Value::as_object)
		.filter(|d| !d.is_empty())
	{
		let items: Vec<_> = deps
			.iter()
			.map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or_default()))
			.collect();
		md.bullets("Dependencies", &items);
	}
	md.hr_section("README", str_of(pkg, "readme"));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_scoped_package_reads_the_registry_and_downloads() {
		let pkg = json!({
			"name": "@scope/name", "version": "1.2.3", "description": "A package",
			"license": { "type": "MIT" }, "homepage": "https://example.test",
			"repository": { "url": "git+https://github.com/scope/name.git" },
			"keywords": ["one", "two"], "maintainers": [{ "name": "Ada" }, { "name": "Bob" }],
			"dependencies": { "left-pad": "^1.3.0" }, "readme": "Hello"
		});
		let mut requests = Vec::new();
		let done = run("https://www.npmjs.com/package/@scope/name", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://registry.npmjs.org/") {
				Fetched::json(&pkg)
			} else {
				Fetched::json(&json!({ "downloads": 12_345 }))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://registry.npmjs.org/@scope/name/latest",
			"https://api.npmjs.org/downloads/point/last-week/%40scope%2Fname"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("npm", Some("@scope/name")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# @scope/name\n\nA package\n\n**Latest:** 1.2.3 · **License:** MIT\n**Weekly \
			 Downloads:** 12K\n\n"
		));
		assert!(md.contains(
			"**Repository:** https://github.com/scope/name\n**Keywords:** one, two\n**Maintainers:** \
			 Ada, Bob\n"
		));
		assert!(md.contains("\n## Dependencies\n\n- left-pad: ^1.3.0\n"));
		assert!(md.ends_with("\n---\n\n## README\n\nHello\n"));
	}

	#[test]
	fn a_missing_download_count_is_left_out() {
		let done = run("https://npmjs.com/package/lodash", |request| {
			if request.url.starts_with("https://registry.npmjs.org/") {
				Fetched::json(&json!({ "name": "lodash", "version": "4.17.21", "license": "MIT" }))
			} else {
				Fetched::status(500)
			}
		})
		.unwrap();
		assert_eq!(done.markdown, "# lodash\n\n**Latest:** 4.17.21 · **License:** MIT\n\n");
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://www.npmjs.com/settings", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://www.npmjs.com/package/lodash", |_| Fetched::status(404)), None);
	}
}
