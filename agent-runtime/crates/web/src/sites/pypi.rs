//! `PyPI` (`pypi.org/project/<name>`): package metadata from the `PyPI` JSON
//! API and the weekly download count from pypistats.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch, format_number,
	helpers::{Md, fetch_json, host_segs},
	str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "pypi", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["pypi.org", "www.pypi.org"])?;
	let ["project", name, ..] = segs.as_slice() else {
		return None;
	};
	let name = (*name).to_owned();
	fetch_json(format!("https://pypi.org/pypi/{name}/json"), move |data, _| {
		let recent = format!("https://pypistats.org/api/packages/{name}/recent");
		fetch(Fetch::get(recent).accept_json(), move |reply, _| {
			let info = data.get("info")?;
			let weekly = reply
				.json_value()
				.and_then(|s| u64_of(s.get("data")?, "last_week"));
			let title = str_of(info, "name").unwrap_or(&name);
			let mut md = Md::new(title);
			md.desc(str_of(info, "summary"))
				.row(&[
					("Latest", Some(str_of(info, "version").unwrap_or("unknown"))),
					("License", str_of(info, "license")),
				])
				.kv("Weekly Downloads", weekly.map(|n| format_number(n as f64)))
				.nl();
			if let Some(author) = str_of(info, "author") {
				md.fmt(format_args!("**Author:** {author}"));
				if let Some(email) = str_of(info, "author_email") {
					md.fmt(format_args!(" <{email}>"));
				}
				md.nl();
			}
			md.kv("Python", str_of(info, "requires_python"))
				.kv("Homepage", str_of(info, "home_page"));
			if let Some(urls) = info
				.get("project_urls")
				.and_then(Value::as_object)
				.filter(|m| !m.is_empty())
			{
				md.raw("\n**Project URLs:**\n");
				for (k, v) in urls {
					if let Some(u) = v.as_str() {
						md.fmt(format_args!("- {k}: {u}\n"));
					}
				}
			}
			if let Some(kw) = str_of(info, "keywords") {
				md.fmt(format_args!("\n**Keywords:** {kw}\n"));
			}
			md.bullets("Dependencies", &strs_of(&data, "requires_dist"))
				.hr_section("Description", str_of(info, "description"))
				.done("pypi", title, "Fetched via PyPI JSON API")
		})
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"info": {
				"name": "requests", "version": "2.32.0", "summary": "Python HTTP for Humans.",
				"description": "Requests is an elegant HTTP library.\n", "author": "Kenneth Reitz",
				"author_email": "me@kennethreitz.org", "license": "Apache-2.0",
				"home_page": "https://requests.readthedocs.io", "requires_python": ">=3.8",
				"project_urls": { "Source": "https://github.com/psf/requests" }, "keywords": "http,client"
			},
			"requires_dist": ["urllib3>=1.21.1", "certifi>=2017.4.17"]
		})
	}

	#[test]
	fn a_project_page_reads_both_apis() {
		let mut requests = Vec::new();
		let done = run("https://pypi.org/project/requests/2.32.0/", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://pypistats.org/") {
				Fetched::json(&json!({ "data": { "last_week": 12_345_678 } }))
			} else {
				Fetched::json(&api())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://pypi.org/pypi/requests/json",
			"https://pypistats.org/api/packages/requests/recent"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("pypi", Some("requests")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# requests\n\nPython HTTP for Humans.\n\n**Latest:** 2.32.0 · **License:** Apache-2.0\n**Weekly Downloads:** 12M\n\n**Author:** Kenneth Reitz <me@kennethreitz.org>\n**Python:** >=3.8\n**Homepage:** https://requests.readthedocs.io\n"
		));
		assert!(md.contains("\n**Project URLs:**\n- Source: https://github.com/psf/requests\n"));
		assert!(md.contains("\n**Keywords:** http,client\n"));
		assert!(md.contains("\n## Dependencies\n\n- urllib3>=1.21.1\n- certifi>=2017.4.17\n"));
		assert!(md.contains("\n---\n\n## Description\n\nRequests is an elegant HTTP library.\n"));
		assert_eq!(done.notes, ["Fetched via PyPI JSON API"]);
	}

	#[test]
	fn missing_download_stats_are_left_out() {
		let done = run("https://www.pypi.org/project/requests/", |request| {
			if request.url.starts_with("https://pypistats.org/") {
				Fetched::status(503)
			} else {
				Fetched::json(&json!({ "info": { "name": "requests", "version": "2.32.0" } }))
			}
		})
		.unwrap();
		assert_eq!(done.markdown, "# requests\n\n**Latest:** 2.32.0\n\n");
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://pypi.org/search?q=requests", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://pypi.org/project/requests/", |_| Fetched::status(404)), None);
	}
}
