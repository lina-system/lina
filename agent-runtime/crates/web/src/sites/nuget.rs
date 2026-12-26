//! `NuGet` (`nuget.org`): the registration index for a package, the requested
//! or latest catalog entry, and total downloads from the search API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, decode_lossy, fetch_json, host_is, strip_prefix_icase},
	iso_date, segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "nuget", open };

const REG: &str = "https://api.nuget.org/v3/registration5-gz-semver2";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["www.nuget.org", "nuget.org"]) {
		return None;
	}
	let mut parts = strip_prefix_icase(url.path(), "/packages/")?.split('/');
	let pkg = decode_lossy(parts.next()?);
	if pkg.is_empty() {
		return None;
	}
	let req = parts.next().filter(|v| !v.is_empty()).map(decode_lossy);
	fetch_json(format!("{REG}/{}/index.json", pkg.to_lowercase()), move |index, _| {
		let pages = arr_of(&index, "items").to_vec();
		(!pages.is_empty())
			.then(|| walk(pages, Vec::new(), req, pkg))
			.flatten()
	})
}

fn walk(
	pages: Vec<Value>,
	mut slots: Vec<Option<Vec<Value>>>,
	req: Option<String>,
	pkg: String,
) -> Option<Action> {
	let Some(page) = pages.first().cloned() else {
		return finish(slots, req, pkg);
	};
	let rest = pages[1..].to_vec();
	if let Some(items) = page.get("items").and_then(Value::as_array).cloned() {
		slots.push(Some(items));
		return walk(rest, slots, req, pkg);
	}
	if let Some(id) = str_of(&page, "@id").map(str::to_owned) {
		return super::fetch(super::Fetch::get(id).accept_json(), move |reply, _| {
			let items = reply
				.json_value()
				.and_then(|v| v.get("items")?.as_array().cloned());
			slots.push(items);
			walk(rest, slots, req, pkg)
		});
	}
	slots.push(None);
	walk(rest, slots, req, pkg)
}

fn finish(slots: Vec<Option<Vec<Value>>>, req: Option<String>, pkg: String) -> Option<Action> {
	let latest = slots.last()?.as_ref().filter(|i| !i.is_empty())?.clone();
	let target = req
		.as_deref()
		.and_then(|ver| {
			slots.iter().flatten().flatten().find_map(|item| {
				let e = item.get("catalogEntry")?;
				str_of(e, "version")?
					.eq_ignore_ascii_case(ver)
					.then(|| e.clone())
			})
		})
		.or_else(|| latest.last()?.get("catalogEntry").cloned())?;
	let query = format!(
		"https://api.nuget.org/v3/query?q=packageid:{}&prerelease=true&take=1",
		segment(&pkg)
	);
	super::fetch(super::Fetch::get(query).accept_json(), move |reply, _| {
		let downloads = reply
			.json_value()
			.and_then(|d| u64_of(arr_of(&d, "data").first()?, "totalDownloads"));
		render(&target, &latest, downloads).done(
			"nuget",
			str_of(&target, "id").unwrap_or_default(),
			"Fetched via NuGet API",
		)
	})
}

fn render(entry: &Value, latest: &[Value], downloads: Option<u64>) -> Md {
	let mut md = Md::new(str_of(entry, "id").unwrap_or_default());
	let lic = str_of(entry, "licenseExpression")
		.map(str::to_owned)
		.or_else(|| str_of(entry, "licenseUrl").map(|u| format!("[View]({u})")));
	md.desc(str_of(entry, "description"))
		.row_str(&[
			("Version", Some(str_of(entry, "version").unwrap_or("?").to_owned())),
			("License", lic),
		])
		.kv("Total Downloads", downloads.map(|n| format_number(n as f64)))
		.kv("Authors", str_of(entry, "authors"))
		.kv("Project URL", str_of(entry, "projectUrl"))
		.list_kv("Tags", &strs_of(entry, "tags"))
		.kv("Published", str_of(entry, "published").and_then(iso_date));
	let groups = arr_of(entry, "dependencyGroups");
	if groups.iter().any(|g| !arr_of(g, "dependencies").is_empty()) {
		md.h2("Dependencies");
		for g in groups {
			let deps = arr_of(g, "dependencies");
			if deps.is_empty() {
				continue;
			}
			md.fmt(format_args!(
				"### {}\n\n",
				str_of(g, "targetFramework").unwrap_or("All Frameworks")
			));
			for d in deps {
				md.fmt(format_args!(
					"- {} ({})\n",
					str_of(d, "id").unwrap_or_default(),
					str_of(d, "range").unwrap_or_default()
				));
			}
			md.nl();
		}
	}
	if latest.len() > 1 {
		md.raw("## Recent Versions\n\n");
		for item in latest.iter().rev().take(5) {
			let e = item.get("catalogEntry");
			md.fmt(format_args!(
				"- **{}** ({})\n",
				e.and_then(|e| str_of(e, "version")).unwrap_or("?"),
				e.and_then(|e| str_of(e, "published"))
					.and_then(iso_date)
					.unwrap_or("unknown")
			));
		}
	}
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	fn index_with(items: Value) -> Value {
		json!({ "items": [{ "items": items }] })
	}

	#[test]
	fn a_package_reads_the_registration_index_and_download_search() {
		let items = json!([
			{ "catalogEntry": { "id": "Newtonsoft.Json", "version": "12.0.1", "published": "2018-03-01T00:00:00Z",
				"dependencyGroups": [{ "targetFramework": ".NETStandard2.0",
					"dependencies": [{ "id": "System.Text.Json", "range": "4.7.0" }] }] } },
			{ "catalogEntry": { "id": "Newtonsoft.Json", "version": "13.0.3", "authors": "James Newton-King",
				"description": "Json.NET is a popular high-performance JSON framework for .NET",
				"licenseExpression": "MIT", "projectUrl": "https://www.newtonsoft.com/json",
				"tags": ["json"], "published": "2023-03-08T00:00:00Z" } }
		]);
		let mut requests = Vec::new();
		let done = run("https://www.nuget.org/packages/Newtonsoft.Json", |request| {
			requests.push(request.url.clone());
			if request.url.ends_with("/index.json") {
				Fetched::json(&index_with(items.clone()))
			} else {
				Fetched::json(&json!({ "data": [{ "totalDownloads": 3_400_000_000u64 }] }))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://api.nuget.org/v3/registration5-gz-semver2/newtonsoft.json/index.json",
			"https://api.nuget.org/v3/query?q=packageid:Newtonsoft.Json&prerelease=true&take=1"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("nuget", Some("Newtonsoft.Json")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Newtonsoft.Json\n\nJson.NET is a popular high-performance JSON framework for \
			 .NET\n\n**Version:** 13.0.3 · **License:** MIT\n**Total Downloads:** 3.4B\n"
		));
		assert!(md.contains("**Authors:** James Newton-King\n**Project URL:** https://www.newtonsoft.com/json\n**Tags:** json\n**Published:** 2023-03-08\n"));
		assert!(
			md.contains(
				"## Recent Versions\n\n- **13.0.3** (2023-03-08)\n- **12.0.1** (2018-03-01)\n"
			)
		);
	}

	#[test]
	fn a_remote_page_is_fetched_and_a_requested_version_is_selected() {
		let page = json!({ "items": [
			{ "catalogEntry": { "id": "Example", "version": "1.0.0", "published": "2020-01-01T00:00:00Z" } },
			{ "catalogEntry": { "id": "Example", "version": "1.1.0", "published": "2021-01-01T00:00:00Z" } }
		] });
		let mut requests = Vec::new();
		let done = run("https://www.nuget.org/packages/Example/1.0.0", |request| {
			requests.push(request.url.clone());
			if request.url.ends_with("/index.json") {
				Fetched::json(&json!({ "items": [{ "@id": "https://api.nuget.org/v3/registration5-gz-semver2/example/page/1.json" }] }))
			} else if request.url.contains("/page/") {
				Fetched::json(&page)
			} else {
				Fetched::json(&json!({ "data": [] }))
			}
		})
		.unwrap();
		assert_eq!(
			requests[1],
			"https://api.nuget.org/v3/registration5-gz-semver2/example/page/1.json"
		);
		assert!(
			done
				.markdown
				.starts_with("# Example\n\n**Version:** 1.0.0\n")
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://www.nuget.org/profiles/example", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://www.nuget.org/packages/Example", |_| Fetched::status(404)), None);
		assert_eq!(
			run("https://www.nuget.org/packages/Example", |_| {
				Fetched::json(&json!({ "items": [{ "items": [] }] }))
			}),
			None
		);
	}
}
