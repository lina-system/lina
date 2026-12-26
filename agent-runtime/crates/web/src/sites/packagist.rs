//! Packagist (`packagist.org/packages/<vendor>/<name>`): package metadata and
//! the latest stable version from the Packagist JSON API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of, format_number,
	helpers::{Md, decode_lossy, fetch_json, field_strs, host_segs},
	str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "packagist", open };

const DEV_BRANCHES: [&str; 2] = ["dev-master", "dev-main"];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["packagist.org", "www.packagist.org"])?;
	let ["packages", vendor, pkg, ..] = segs.as_slice() else {
		return None;
	};
	let (vendor, pkg) = (decode_lossy(vendor), decode_lossy(pkg));
	fetch_json(format!("https://packagist.org/packages/{vendor}/{pkg}.json"), move |data, _| {
		let p = data.get("package")?;
		let title = str_of(p, "name").unwrap_or(&pkg).to_owned();
		render(p).done("packagist", title, "Fetched via Packagist API")
	})
}

fn render(pkg: &Value) -> Md {
	let (key, latest) = latest_version(pkg.get("versions").and_then(Value::as_object));
	let mut md = Md::new(str_of(pkg, "name").unwrap_or_default());
	let lic = latest
		.map(|v| strs_of(v, "license").join(", "))
		.filter(|s| !s.is_empty());
	md.desc(str_of(pkg, "description")).row(&[
		("Latest", Some(if key.is_empty() { "unknown" } else { &key })),
		("License", lic.as_deref()),
		("Type", str_of(pkg, "type")),
	]);
	if let Some(dl) = pkg.get("downloads") {
		md.fmt(format_args!(
			"**Downloads:** {} total · {}/month\n",
			format_number(f64_of(dl, "total").unwrap_or(0.0)),
			format_number(f64_of(dl, "monthly").unwrap_or(0.0))
		));
	}
	md.kv(
		"Stars",
		u64_of(pkg, "favers")
			.filter(|n| *n > 0)
			.map(|n| format_number(n as f64)),
	)
	.nl();
	if let Some(v) = latest {
		let authors: Vec<_> = arr_of(v, "authors")
			.iter()
			.map(|a| {
				let n = str_of(a, "name").unwrap_or_default();
				str_of(a, "email").map_or_else(|| n.to_owned(), |e| format!("{n} <{e}>"))
			})
			.collect();
		md.list_kv("Authors", &authors);
	}
	let repo = str_of(pkg, "repository").or_else(|| {
		latest?
			.pointer("/source/url")?
			.as_str()
			.map(|s| s.strip_suffix(".git").unwrap_or(s))
	});
	md.list_kv("Maintainers", &field_strs(pkg, "maintainers", "name"))
		.kv("Homepage", latest.and_then(|v| str_of(v, "homepage")))
		.kv("Repository", repo);
	let (stars, forks) =
		(u64_of(pkg, "github_stars").unwrap_or(0), u64_of(pkg, "github_forks").unwrap_or(0));
	if stars > 0 || forks > 0 {
		let mut stats = Vec::new();
		if stars > 0 {
			stats.push(format!("{} stars", format_number(stars as f64)));
		}
		if forks > 0 {
			stats.push(format!("{} forks", format_number(forks as f64)));
		}
		if let Some(i) = u64_of(pkg, "github_open_issues").filter(|n| *n > 0) {
			stats.push(format!("{i} open issues"));
		}
		md.kv_req("GitHub", stats.join(" · "));
	}
	if let Some(v) = latest {
		for (k, heading) in [("require", "Requirements"), ("require-dev", "Dev Requirements")] {
			if let Some(req) = v
				.get(k)
				.and_then(Value::as_object)
				.filter(|m| !m.is_empty())
			{
				let items: Vec<_> = req
					.iter()
					.map(|(d, c)| {
						format!("{d}: {}", c.as_str().map_or_else(|| c.to_string(), str::to_owned))
					})
					.collect();
				md.bullets(heading, &items);
			}
		}
	}
	md
}

fn latest_version(versions: Option<&serde_json::Map<String, Value>>) -> (String, Option<&Value>) {
	let Some(versions) = versions else {
		return (String::new(), None);
	};
	let mut latest: Option<(&String, &Value)> = None;
	for (k, v) in versions {
		if DEV_BRANCHES.contains(&k.as_str()) || k.contains("-dev") {
			continue;
		}
		let newer = match (str_of(v, "time"), latest.and_then(|(_, l)| str_of(l, "time"))) {
			(Some(t), Some(lt)) => t > lt,
			_ => latest.is_none(),
		};
		if newer {
			latest = Some((k, v));
		}
	}
	if let Some((k, v)) = latest {
		return (k.clone(), Some(v));
	}
	DEV_BRANCHES
		.into_iter()
		.find_map(|k| versions.get(k))
		.or_else(|| versions.values().next())
		.map_or_else(
			|| (String::new(), None),
			|v| (str_of(v, "version").unwrap_or_default().to_owned(), Some(v)),
		)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"package": {
				"name": "laravel/framework",
				"description": "The Laravel framework.",
				"type": "library",
				"repository": "https://github.com/laravel/framework",
				"github_stars": 78_000,
				"github_forks": 24_000,
				"github_open_issues": 700,
				"favers": 20_000,
				"downloads": { "total": 1_200_000_000, "monthly": 12_300_000, "daily": 500_000 },
				"maintainers": [{ "name": "Taylor Otwell" }],
				"versions": {
					"v11.0.0": {
						"version": "v11.0.0",
						"time": "2024-06-01T00:00:00+00:00",
						"license": ["MIT"],
						"homepage": "https://laravel.com",
						"authors": [{ "name": "Taylor Otwell", "email": "taylor@laravel.com" }],
						"require": { "php": "^8.2" },
						"require-dev": { "phpunit/phpunit": "^10.0" }
					},
					"v10.0.0": {
						"version": "v10.0.0",
						"time": "2024-01-01T00:00:00+00:00",
						"license": ["MIT"]
					}
				}
			}
		})
	}

	#[test]
	fn a_package_page_picks_the_newest_stable_version() {
		let done = run("https://packagist.org/packages/laravel/framework", |request| {
			assert_eq!(request.url, "https://packagist.org/packages/laravel/framework.json");
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(done.method, "packagist");
		assert_eq!(done.title.as_deref(), Some("laravel/framework"));
		assert_eq!(done.notes, ["Fetched via Packagist API"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# laravel/framework\n\nThe Laravel framework.\n\n\
			 **Latest:** v11.0.0 · **License:** MIT · **Type:** library\n\
			 **Downloads:** 1.2B total · 12M/month\n**Stars:** 20K\n\n\
			 **Authors:** Taylor Otwell <taylor@laravel.com>\n**Maintainers:** Taylor Otwell\n\
			 **Homepage:** https://laravel.com\n**Repository:** https://github.com/laravel/framework\n\
			 **GitHub:** 78K stars · 24K forks · 700 open issues\n"
		));
		assert!(md.ends_with(
			"\n## Requirements\n\n- php: ^8.2\n\n## Dev Requirements\n\n- phpunit/phpunit: ^10.0\n"
		));
	}

	#[test]
	fn a_dev_only_package_falls_back_to_its_branch() {
		let done = run("https://www.packagist.org/packages/acme/dev-only", |_| {
			Fetched::json(&json!({
				"package": {
					"name": "acme/dev-only",
					"versions": { "dev-master": { "version": "dev-master", "source": { "url": "https://github.com/acme/dev-only.git" } } }
				}
			}))
		})
		.unwrap();
		assert_eq!(done.markdown, "# acme/dev-only\n\n**Latest:** dev-master\n\n**Repository:** https://github.com/acme/dev-only\n");
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://packagist.org/search/?q=laravel", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://example.com/packages/laravel/framework", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://packagist.org/packages/laravel/framework", |_| Fetched::status(404)),
			None
		);
	}
}
