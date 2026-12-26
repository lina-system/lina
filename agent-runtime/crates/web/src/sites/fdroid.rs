//! F-Droid (`f-droid.org/packages/<app>`): package metadata from the F-Droid
//! API, with localized name, summary and description.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, decode_lossy, fetch_json, host_segs, push_unique, raw_strs},
	segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "fdroid", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["f-droid.org", "www.f-droid.org"])?;
	let pkg = match segs.as_slice() {
		["packages", p, ..] | ["en", "packages", p, ..] => decode_lossy(p),
		_ => return None,
	};
	if pkg.is_empty() {
		return None;
	}
	let api = format!("https://f-droid.org/api/v1/packages/{}", segment(&pkg));
	fetch_json(api, move |data, _| {
		let name = localized(data.get("name")).unwrap_or_else(|| pkg.clone());
		let author = str_of(&data, "authorName")
			.or_else(|| {
				data
					.get("author")
					.and_then(Value::as_str)
					.map(str::trim)
					.filter(|s| !s.is_empty())
			})
			.or_else(|| data.get("author").and_then(|a| str_of(a, "name")))
			.or_else(|| str_of(&data, "authorEmail"));
		let email = str_of(&data, "authorEmail")
			.or_else(|| data.get("author").and_then(|a| str_of(a, "email")));
		let mut features = Vec::new();
		for src in std::iter::once(&data).chain(arr_of(&data, "packages")) {
			for f in arr_of(src, "antiFeatures").iter().filter_map(Value::as_str) {
				push_unique(&mut features, f);
			}
		}
		let mut md = Md::new(&name);
		md.desc(localized(data.get("summary"))).row(&[
			("Package", Some(pkg.as_str())),
			("Latest", suggested_version(&data)),
			("License", str_of(&data, "license")),
		]);
		if let Some(a) = author {
			md.fmt(format_args!("**Author:** {a}"));
			if let Some(e) = email.filter(|e| *e != a) {
				md.fmt(format_args!(" <{e}>"));
			}
			md.nl();
		}
		md.kv("Source Code", str_of(&data, "sourceCode"))
			.list_kv("Categories", &raw_strs(&data, "categories"))
			.list_kv("Anti-Features", &features)
			.section("Description", localized(data.get("description")));
		let vers: Vec<_> = arr_of(&data, "packages")
			.iter()
			.take(10)
			.map(|v| {
				let lbl = str_of(v, "versionName").unwrap_or("unknown");
				u64_of(v, "versionCode")
					.filter(|c| *c > 0)
					.map_or_else(|| lbl.to_owned(), |c| format!("{lbl} ({c})"))
			})
			.collect();
		md.bullets("Version History", &vers)
			.done("fdroid", name, "Fetched via F-Droid API")
	})
}

fn localized(value: Option<&Value>) -> Option<String> {
	match value? {
		Value::String(s) => Some(s.clone()),
		Value::Object(map) => ["en-US", "en_US", "en"]
			.into_iter()
			.find_map(|k| map.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()))
			.or_else(|| map.values().find_map(Value::as_str))
			.map(str::to_owned),
		_ => None,
	}
}

fn suggested_version(data: &Value) -> Option<&str> {
	str_of(data, "suggestedVersionName")
		.or_else(|| {
			let code = u64_of(data, "suggestedVersionCode").filter(|c| *c > 0)?;
			arr_of(data, "packages")
				.iter()
				.find(|p| u64_of(p, "versionCode") == Some(code))
				.and_then(|p| str_of(p, "versionName"))
		})
		.or_else(|| {
			arr_of(data, "packages")
				.first()
				.and_then(|p| str_of(p, "versionName"))
		})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_package_page_reads_the_localized_metadata() {
		let data = json!({
			"packageName": "org.fdroid.fdroid", "license": "GPL-3.0-or-later",
			"name": { "en-US": "F-Droid", "de": "F-Droid DE" },
			"summary": { "en-US": "An app store" },
			"description": { "en-US": "Install and update apps." },
			"author": { "name": "The F-Droid Team", "email": "team@f-droid.org" },
			"sourceCode": "https://gitlab.com/fdroid/fdroidclient",
			"categories": ["System"], "antiFeatures": ["NonFreeNet"],
			"suggestedVersionCode": 10_200_000,
			"packages": [
				{ "versionName": "1.2", "versionCode": 10_200_000, "antiFeatures": ["Tracking"] },
				{ "versionName": "1.1", "versionCode": 10_100_000 }
			]
		});
		let mut requests = Vec::new();
		let done = run("https://f-droid.org/en/packages/org.fdroid.fdroid/", |request| {
			requests.push(request.url.clone());
			Fetched::json(&data)
		})
		.unwrap();
		assert_eq!(requests, ["https://f-droid.org/api/v1/packages/org.fdroid.fdroid"]);
		assert_eq!((done.method, done.title.as_deref()), ("fdroid", Some("F-Droid")));
		let md = &done.markdown;
		assert!(md.starts_with("# F-Droid\n\nAn app store\n\n**Package:** org.fdroid.fdroid · **Latest:** 1.2 · **License:** GPL-3.0-or-later\n**Author:** The F-Droid Team <team@f-droid.org>\n**Source Code:** https://gitlab.com/fdroid/fdroidclient\n**Categories:** System\n**Anti-Features:** NonFreeNet, Tracking\n\n## Description\n\nInstall and update apps.\n\n## Version History\n\n- 1.2 (10200000)\n- 1.1 (10100000)\n"));
	}

	#[test]
	fn a_plain_package_name_falls_back_to_its_path() {
		let data = json!({ "packages": [{ "versionName": "0.1", "versionCode": 1 }] });
		let done =
			run("https://www.f-droid.org/packages/com.example%20app", |_| Fetched::json(&data))
				.unwrap();
		assert_eq!(done.title.as_deref(), Some("com.example app"));
		assert!(done.markdown.starts_with(
			"# com.example app\n\n**Package:** com.example app · **Latest:** 0.1\n\n## Version \
			 History\n\n- 0.1 (1)\n"
		));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://f-droid.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.test/packages/org.example", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://f-droid.org/packages/org.example", |_| Fetched::status(503)), None);
	}
}
