//! Firefox Add-ons (`addons.mozilla.org/…/addon/<slug>`): addon metadata from
//! the AMO API, with localized fields and the current version's permissions.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, arr_of, f64_of, fetch, format_number,
	helpers::{Md, decode_lossy, field_strs, host_segs, push_unique},
	html_to_markdown, segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "firefox-addons", open };

const PERMISSION_PREVIEW: usize = 40;

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["addons.mozilla.org"])?;
	let idx = segs.iter().position(|s| *s == "addon")?;
	let slug = decode_lossy(segs.get(idx + 1).copied()?);
	if slug.is_empty() {
		return None;
	}
	let page = url.as_str().to_owned();
	let api = format!("https://addons.mozilla.org/api/v5/addons/addon/{}/", segment(&slug));
	fetch(Fetch::get(api).accept_json(), move |reply, _| {
		let data = reply.json_value()?;
		let locale = str_of(&data, "default_locale").unwrap_or("en-US");
		let name = localized(data.get("name"), locale).unwrap_or_else(|| slug.clone());
		let desc = localized(data.get("description"), locale)
			.map(|h| html_to_markdown(&h, None))
			.filter(|m| !m.is_empty());
		let authors = field_strs(&data, "authors", "name");
		let ratings = data.get("ratings");
		let users =
			u64_of(&data, "average_daily_users").or_else(|| u64_of(&data, "weekly_downloads"));
		let current = data.get("current_version");
		let license = current.and_then(|v| v.get("license"));
		let lic_name = localized(license.and_then(|l| l.get("name")), locale)
			.or_else(|| license.and_then(|l| str_of(l, "slug").map(str::to_owned)));
		let lic_url = license.and_then(|l| str_of(l, "url"));
		let hp = data.get("homepage");
		let homepage = localized(hp.and_then(|h| h.get("url")), locale)
			.or_else(|| localized(hp.and_then(|h| h.get("outgoing")), locale))
			.filter(|s| !s.is_empty());
		let mut md = Md::new(&name);
		md.desc(localized(data.get("summary"), locale)).list_kv(
			if authors.len() > 1 {
				"Authors"
			} else {
				"Author"
			},
			&authors,
		);
		if let Some(r) = ratings.and_then(|r| f64_of(r, "average")) {
			md.fmt(format_args!("**Rating:** {r:.2}"));
			if let Some(c) = ratings.and_then(|r| u64_of(r, "count")) {
				md.fmt(format_args!(" ({} reviews)", format_number(c as f64)));
			}
			md.nl();
		}
		md.kv("Users", users.map(|u| format_number(u as f64)))
			.kv("Version", current.and_then(|v| str_of(v, "version")))
			.list_kv("Categories", &categories(data.get("categories")));
		match (lic_name, lic_url) {
			(Some(n), Some(u)) => md.kv_req("License", format_args!("[{n}]({u})")),
			(Some(n), None) => md.kv_req("License", n),
			(None, Some(u)) => md.kv_req("License", u),
			_ => &mut md,
		};
		md.kv("Homepage", homepage).section("Description", desc);
		let perms = permissions(current.and_then(|v| v.get("file")));
		if !perms.is_empty() {
			let shown = perms.len().min(PERMISSION_PREVIEW);
			md.fmt(format_args!("\n## Permissions ({})\n\n", perms.len()));
			for p in &perms[..shown] {
				md.fmt(format_args!("- {p}\n"));
			}
			if perms.len() > shown {
				md.fmt(format_args!("\n[…{} permissions elided…]\n", perms.len() - shown));
			}
		}
		let final_url = str_of(&data, "url")
			.map(str::to_owned)
			.or_else(|| (!reply.url.is_empty()).then_some(reply.url))
			.unwrap_or(page);
		Done::new(md.finish(), "firefox-addons")
			.title(name)
			.url(final_url)
			.note("Fetched via Firefox Add-ons API")
			.finish()
	})
}

fn localized(value: Option<&Value>, default: &str) -> Option<String> {
	match value? {
		Value::String(s) => Some(s.clone()),
		Value::Object(map) => [default, "en-US", "en_US", "en"]
			.into_iter()
			.find_map(|k| map.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()))
			.or_else(|| map.values().find_map(Value::as_str))
			.map(str::to_owned),
		_ => None,
	}
}

fn categories(value: Option<&Value>) -> Vec<&str> {
	let mut out = Vec::new();
	match value {
		Some(Value::Array(items)) => {
			out.extend(
				items
					.iter()
					.filter_map(Value::as_str)
					.filter(|s| !s.is_empty()),
			);
		},
		Some(Value::Object(lists)) => {
			for list in lists.values().filter_map(Value::as_array) {
				for s in list
					.iter()
					.filter_map(Value::as_str)
					.filter(|s| !s.is_empty())
				{
					push_unique(&mut out, s);
				}
			}
		},
		_ => {},
	}
	out
}

fn permissions(file: Option<&Value>) -> Vec<&str> {
	let Some(file) = file else { return Vec::new() };
	let mut out = Vec::new();
	for key in
		["permissions", "host_permissions", "optional_permissions", "optional_host_permissions"]
	{
		for p in arr_of(file, key)
			.iter()
			.filter_map(Value::as_str)
			.filter(|s| !s.is_empty())
		{
			push_unique(&mut out, p);
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_addon_page_reads_localized_metadata_and_permissions() {
		let addon = json!({
			"name": { "en-US": "uBlock Origin" }, "summary": { "en-US": "An efficient content blocker." },
			"description": { "en-US": "<p>A content blocker.</p>" }, "default_locale": "en-US",
			"authors": [{ "name": "Raymond Hill" }, { "name": " Nik Rolls " }, { "name": null }],
			"average_daily_users": 7_000_000, "weekly_downloads": 1,
			"ratings": { "average": 4.5, "count": 1234 },
			"categories": { "extension": ["Privacy & Security", "Productivity", "Privacy & Security"] },
			"homepage": { "url": { "en-US": "https://github.com/gorhill/uBlock" } },
			"url": "https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/",
			"current_version": {
				"version": "1.57.2",
				"license": { "name": { "en-US": "GPL-3.0" }, "slug": "GPL-3.0", "url": "https://example.test/gpl" },
				"file": {
					"permissions": ["storage", "<all_urls>", "storage"],
					"host_permissions": ["<all_urls>"],
					"optional_permissions": ["tabs", "alarms"],
					"optional_host_permissions": ["webRequest"]
				}
			}
		});
		let mut requests = Vec::new();
		let done = run("https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/", |request| {
			requests.push(request.url.clone());
			Fetched::json(&addon)
		})
		.unwrap();
		assert_eq!(requests, ["https://addons.mozilla.org/api/v5/addons/addon/ublock-origin/"]);
		assert_eq!((done.method, done.title.as_deref()), ("firefox-addons", Some("uBlock Origin")));
		assert_eq!(
			done.url.as_deref(),
			Some("https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/")
		);
		let md = &done.markdown;
		assert!(md.starts_with("# uBlock Origin\n\nAn efficient content blocker.\n\n**Authors:** Raymond Hill, Nik Rolls\n**Rating:** 4.50 (1.2K reviews)\n**Users:** 7M\n**Version:** 1.57.2\n**Categories:** Privacy & Security, Productivity\n**License:** [GPL-3.0](https://example.test/gpl)\n**Homepage:** https://github.com/gorhill/uBlock\n\n## Description\n\nA content blocker.\n\n## Permissions (5)\n\n- storage\n- <all_urls>\n- tabs\n- alarms\n- webRequest\n"));
	}

	#[test]
	fn more_than_forty_permissions_are_elided() {
		let permissions: Vec<String> = (0..41).map(|index| format!("permission{index}")).collect();
		let addon = json!({
			"name": { "en-US": "Many" }, "categories": ["Other"],
			"current_version": { "version": "1.0", "file": { "permissions": permissions } }
		});
		let done = run("https://addons.mozilla.org/addon/many", |_| Fetched::json(&addon)).unwrap();
		let md = &done.markdown;
		assert!(md.contains("## Permissions (41)\n\n- permission0\n"));
		assert!(md.contains("- permission39\n"));
		assert!(!md.contains("- permission40\n"));
		assert!(md.contains("[…1 permissions elided…]"));
		assert!(md.contains("**Categories:** Other\n"));
		assert!(!md.contains("**License:**"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://addons.mozilla.org/firefox/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/addon/many", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://addons.mozilla.org/addon/many", |_| Fetched::status(404)), None);
	}
}
