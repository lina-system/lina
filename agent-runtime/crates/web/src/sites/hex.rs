//! Hex.pm (`hex.pm/packages/<name>`): package metadata, download counts and
//! links from the Hex API, then the latest release's requirements.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, decode_segment, fetch, format_number,
	helpers::{Md, fetch_json, flag, host_segs},
	iso_date, segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "hex", open };

const NOTE: &str = "Fetched via Hex.pm API";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["hex.pm", "www.hex.pm"])?;
	let ["packages", raw, ..] = segs.as_slice() else {
		return None;
	};
	let name = decode_segment(raw)?.into_owned();
	fetch_json(format!("https://hex.pm/api/packages/{}", segment(&name)), move |data, _| {
		let ver = str_of(&data, "latest_stable_version")
			.or_else(|| str_of(&data, "latest_version"))
			.unwrap_or("unknown")
			.to_owned();
		let mut md = summary(&name, &data, &ver);
		let releases = arr_of(&data, "releases").to_vec();
		if releases.is_empty() {
			return md.done("hex", name, NOTE);
		}
		let latest =
			format!("https://hex.pm/api/packages/{}/releases/{}", segment(&name), segment(&ver));
		fetch(Fetch::get(latest).accept_json(), move |reply, _| {
			if let Some(reqs) = reply
				.json_value()
				.and_then(|d| d.get("requirements")?.as_object().cloned())
				.filter(|r| !r.is_empty())
			{
				md.h2(format_args!("Dependencies ({ver})"));
				for (k, v) in reqs {
					let opt = if flag(&v, "optional") {
						" (optional)"
					} else {
						""
					};
					md.fmt(format_args!(
						"- {k}: {}{opt}\n",
						v["requirement"].as_str().unwrap_or_default()
					));
				}
			}
			let recent: Vec<_> = releases
				.iter()
				.take(10)
				.map(|r| {
					format!(
						"**{}** ({})",
						str_of(r, "version").unwrap_or_default(),
						str_of(r, "inserted_at")
							.and_then(iso_date)
							.unwrap_or_default()
					)
				})
				.collect();
			md.bullets("Recent Releases", &recent)
				.done("hex", name, NOTE)
		})
	})
}

fn summary(fallback: &str, data: &Value, ver: &str) -> Md {
	let meta = data.get("meta");
	let mut md = Md::new(str_of(data, "name").unwrap_or(fallback));
	md.desc(meta.and_then(|m| str_of(m, "description")));
	let lic = meta.map_or_default(|m| strs_of(m, "licenses")).join(", ");
	md.row(&[("Latest", Some(ver)), ("License", (!lic.is_empty()).then_some(lic.as_str()))]);
	if let Some(all) = data
		.get("downloads")
		.and_then(|d| u64_of(d, "all"))
		.filter(|n| *n > 0)
	{
		md.fmt(format_args!("**Total Downloads:** {}", format_number(all as f64)));
		if let Some(w) = data
			.get("downloads")
			.and_then(|d| u64_of(d, "week"))
			.filter(|n| *n > 0)
		{
			md.fmt(format_args!(" · **This Week:** {}", format_number(w as f64)));
		}
		md.nl();
	}
	md.nl();
	if let Some(links) = meta
		.and_then(|m| m.get("links"))
		.and_then(Value::as_object)
		.filter(|l| !l.is_empty())
	{
		md.h2("Links");
		for (k, v) in links {
			md.fmt(format_args!("- **{k}:** {}\n", v.as_str().unwrap_or_default()));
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

	fn package() -> Value {
		json!({
			"name": "phoenix",
			"meta": {
				"description": "Peace of mind from prototype to production",
				"licenses": ["MIT"],
				"links": { "GitHub": "https://github.com/phoenixframework/phoenix", "Docs": "https://hexdocs.pm/phoenix" }
			},
			"downloads": { "all": 456_789_012, "week": 12_345, "day": 1 },
			"latest_version": "1.7.14",
			"latest_stable_version": "1.7.14",
			"releases": [
				{ "version": "1.7.14", "inserted_at": "2024-05-01T00:00:00Z" },
				{ "version": "1.7.13", "inserted_at": "2024-04-01T00:00:00Z" }
			]
		})
	}

	#[test]
	fn a_package_page_renders_metadata_requirements_and_releases() {
		let mut requests = Vec::new();
		let done = run("https://hex.pm/packages/phoenix", |request| {
			requests.push(request.url.clone());
			if request.url.ends_with("/phoenix") {
				Fetched::json(&package())
			} else {
				Fetched::json(&json!({
					"requirements": {
						"plug": { "app": "plug", "optional": false, "requirement": "~> 1.14" },
						"telemetry": { "app": "telemetry", "optional": true, "requirement": "~> 1.0" }
					}
				}))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://hex.pm/api/packages/phoenix",
			"https://hex.pm/api/packages/phoenix/releases/1.7.14"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("hex", Some("phoenix")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# phoenix\n\nPeace of mind from prototype to production\n\n**Latest:** 1.7.14 · \
			 **License:** MIT\n"
		));
		assert!(md.contains("**Total Downloads:** 457M · **This Week:** 12K\n\n"));
		assert!(md.contains("## Links\n\n- **GitHub:** https://github.com/phoenixframework/phoenix\n- **Docs:** https://hexdocs.pm/phoenix\n\n"));
		assert!(md.contains(
			"## Dependencies (1.7.14)\n\n- plug: ~> 1.14\n- telemetry: ~> 1.0 (optional)\n\n"
		));
		assert!(
			md.contains(
				"## Recent Releases\n\n- **1.7.14** (2024-05-01)\n- **1.7.13** (2024-04-01)\n"
			)
		);
		assert_eq!(done.notes, ["Fetched via Hex.pm API"]);
	}

	#[test]
	fn a_package_without_releases_takes_one_request_and_a_failed_lookup_lists_releases() {
		let done = run("https://hex.pm/packages/phoenix", |request| {
			assert_eq!(request.url, "https://hex.pm/api/packages/phoenix");
			Fetched::json(&json!({ "name": "phoenix" }))
		})
		.unwrap();
		assert!(
			done
				.markdown
				.starts_with("# phoenix\n\n**Latest:** unknown\n\n")
		);

		let done = run("https://www.hex.pm/packages/phoenix", |request| {
			if request.url.ends_with("/phoenix") {
				Fetched::json(&package())
			} else {
				Fetched::status(500)
			}
		})
		.unwrap();
		assert!(!done.markdown.contains("## Dependencies"));
		assert!(
			done
				.markdown
				.contains("## Recent Releases\n\n- **1.7.14** (2024-05-01)\n")
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://hex.pm/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://hex.pm/invalid", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.test/packages/phoenix", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://hex.pm/packages/phoenix", |_| Fetched::status(404)), None);
	}
}
