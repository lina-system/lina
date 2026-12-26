//! `MetaCPAN` (`metacpan.org/pod/Module`, `metacpan.org/release/Distribution`):
//! module and release metadata from the fastapi.metacpan.org API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch,
	helpers::{Md, decode_lossy, host_segs},
	i64_of, str_of, strs_of, unix_date,
};

pub const SITE: Site = Site { name: "metacpan", open };

const API: &str = "https://fastapi.metacpan.org/v1";
const NOTE: &str = "Fetched via MetaCPAN API";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["metacpan.org", "www.metacpan.org"])?;
	match segs.as_slice() {
		["pod", name, ..] => {
			let name = decode_lossy(name);
			fetch(Fetch::get(format!("{API}/module/{name}")), move |reply, _| {
				let module = reply.json_value()?;
				let dist = str_of(&module, "distribution")
					.unwrap_or("undefined")
					.to_owned();
				fetch(Fetch::get(format!("{API}/release/{dist}")), move |reply, _| {
					let title = str_of(&module, "name").unwrap_or("undefined").to_owned();
					let mut md = render(&module, reply.json_value().as_ref(), true);
					md.done("metacpan", title, NOTE)
				})
			})
		},
		["release", first, rest @ ..] => {
			if url
				.path()
				.strip_prefix("/release/")
				.is_some_and(|r| r.contains("//"))
			{
				return None;
			}
			let dist = decode_lossy(rest.first().copied().unwrap_or(first));
			fetch(Fetch::get(format!("{API}/release/{dist}")), move |reply, _| {
				let release = reply.json_value()?;
				let title = str_of(&release, "distribution").unwrap_or(&dist).to_owned();
				render(&release, Some(&release), false).done("metacpan", title, NOTE)
			})
		},
		_ => None,
	}
}

fn render(primary: &Value, release: Option<&Value>, is_module: bool) -> Md {
	let name =
		str_of(primary, if is_module { "name" } else { "distribution" }).unwrap_or("undefined");
	let author = str_of(primary, "author").unwrap_or("undefined");
	let mut md = Md::new(name);
	md.desc(str_of(primary, "abstract"))
		.fmt(format_args!("**Version:** {}", str_of(primary, "version").unwrap_or("undefined")));
	if is_module {
		md.fmt(format_args!(
			" · **Distribution:** {}",
			str_of(primary, "distribution").unwrap_or("undefined")
		));
	}
	md.fmt(format_args!(" · **Author:** [{author}](https://metacpan.org/author/{author})\n"));
	if let Some(rel) = release {
		md.list_kv("License", &strs_of(rel, "license"));
		if !is_module
			&& let Some(t) = rel
				.get("stat")
				.and_then(|s| i64_of(s, "mtime"))
				.filter(|t| *t != 0)
		{
			md.kv_req("Released", unix_date(t));
		}
		if let Some(res) = rel.pointer("/metadata/resources") {
			let repo = res
				.get("repository")
				.and_then(|r| str_of(r, "web").or_else(|| str_of(r, "url")));
			md.kv("Repository", repo)
				.kv("Homepage", str_of(res, "homepage"))
				.kv("Issues", res.get("bugtracker").and_then(|b| str_of(b, "web")));
		}
		let deps: Vec<_> = arr_of(rel, "dependency")
			.iter()
			.filter(|d| {
				str_of(d, "phase") == Some("runtime")
					&& str_of(d, "relationship") == Some("requires")
					&& str_of(d, "module") != Some("perl")
			})
			.collect();
		if !deps.is_empty() {
			md.h2("Dependencies");
			for d in deps.iter().take(20) {
				md.fmt(format_args!("- **{}**", str_of(d, "module").unwrap_or_default()));
				if let Some(v) = str_of(d, "version").filter(|v| *v != "0") {
					md.fmt(format_args!(" >= {v}"));
				}
				md.nl();
			}
			if deps.len() > 20 {
				md.fmt(format_args!("\n[…{} dependencies elided…]\n", deps.len() - 20));
			}
		}
	}
	md.fmt(format_args!("\n## Installation\n\n```bash\ncpanm {name}\n```\n"));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn module_data() -> Value {
		json!({
			"name": "Moose", "version": "2.2207", "abstract": "A postmodern object system", "author": "ETHER",
			"distribution": "Moose", "release": "Moose-2.2207", "path": "lib/Moose.pm"
		})
	}

	fn release_data() -> Value {
		json!({
			"name": "Moose", "version": "2.2207", "abstract": "A postmodern object system", "author": "ETHER",
			"distribution": "Moose", "license": ["perl_5"], "stat": { "mtime": 1_704_067_200 },
			"dependency": [
				{ "module": "perl", "version": "5.008", "phase": "runtime", "relationship": "requires" },
				{ "module": "Carp", "version": "1.0", "phase": "runtime", "relationship": "requires" },
				{ "module": "Test::More", "version": "0.88", "phase": "test", "relationship": "requires" }
			],
			"metadata": { "resources": {
				"repository": { "url": "https://github.com/example/Moose" },
				"homepage": "https://metacpan.org/release/Moose",
				"bugtracker": { "web": "https://github.com/example/Moose/issues" }
			} }
		})
	}

	#[test]
	fn a_module_page_adds_release_details_and_dependencies() {
		let mut requests = Vec::new();
		let done = run("https://metacpan.org/pod/Moose", |request| {
			requests.push(request.url.clone());
			if request.url.ends_with("/release/Moose") {
				Fetched::json(&release_data())
			} else {
				Fetched::json(&module_data())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://fastapi.metacpan.org/v1/module/Moose",
			"https://fastapi.metacpan.org/v1/release/Moose"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("metacpan", Some("Moose")));
		let md = &done.markdown;
		assert!(md.starts_with("# Moose\n\nA postmodern object system\n\n"));
		assert!(md.contains("**Version:** 2.2207 · **Distribution:** Moose · **Author:** [ETHER](https://metacpan.org/author/ETHER)\n"));
		assert!(md.contains("**License:** perl_5\n**Repository:** https://github.com/example/Moose\n**Homepage:** https://metacpan.org/release/Moose\n**Issues:** https://github.com/example/Moose/issues\n"));
		assert!(md.contains("\n## Dependencies\n\n- **Carp** >= 1.0\n\n## Installation\n"));
		assert!(md.ends_with("```bash\ncpanm Moose\n```\n"));
		assert!(!md.contains("Test::More"));
		assert_eq!(done.notes, ["Fetched via MetaCPAN API"]);
	}

	#[test]
	fn release_urls_work_with_and_without_an_author() {
		for url in ["https://metacpan.org/release/Moose", "https://metacpan.org/release/ETHER/Moose"]
		{
			let mut requests = Vec::new();
			let done = run(url, |request| {
				requests.push(request.url.clone());
				Fetched::json(&release_data())
			})
			.unwrap();
			assert_eq!(requests, ["https://fastapi.metacpan.org/v1/release/Moose"]);
			assert_eq!(done.title.as_deref(), Some("Moose"));
			assert!(
				done
					.markdown
					.starts_with("# Moose\n\nA postmodern object system\n\n")
			);
			assert!(done.markdown.contains(
				"**Version:** 2.2207 · **Author:** [ETHER](https://metacpan.org/author/ETHER)\n"
			));
			assert!(done.markdown.contains("**Released:** 2024-01-01\n"));
			assert!(done.markdown.ends_with("```bash\ncpanm Moose\n```\n"));
		}
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://metacpan.org/about", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://metacpan.org/release/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://metacpan.org/pod/Moose", |_| Fetched::status(404)), None);
	}
}
