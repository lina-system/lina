//! bioRxiv and medRxiv (`biorxiv.org/content/<doi>`): preprint metadata and
//! abstract from the bioRxiv/medRxiv details API in one request.

use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json, is_digits},
	str_of,
};

pub const SITE: Site = Site { name: "biorxiv", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let (server, server_name) = match url.host_str()? {
		"biorxiv.org" | "www.biorxiv.org" => ("biorxiv", "bioRxiv"),
		"medrxiv.org" | "www.medrxiv.org" => ("medrxiv", "medRxiv"),
		_ => return None,
	};
	let rest = url.path().strip_prefix("/content/")?;
	let (pfx, suffix) = rest.split_once('/')?;
	if !pfx.starts_with("10.") || pfx.len() < 7 || !is_digits(&pfx[3..]) || suffix.is_empty() {
		return None;
	}
	let raw = rest.split([' ', '\t', '?', '#']).next()?;
	let end = raw
		.rfind('v')
		.filter(|&i| i + 1 < raw.len() && is_digits(&raw[i + 1..]))
		.unwrap_or(raw.len());
	let s = &raw[..end];
	let doi = s
		.strip_suffix(".full.pdf")
		.or_else(|| s.strip_suffix(".full"))
		.unwrap_or(s)
		.to_owned();
	fetch_json(format!("https://api.{server}.org/details/{server}/{doi}/na/json"), move |data, _| {
		let paper = arr_of(&data, "collection").last()?;
		let title = str_of(paper, "title").unwrap_or("Untitled Preprint");
		let pdoi = str_of(paper, "biorxiv_doi")
			.or_else(|| str_of(paper, "medrxiv_doi"))
			.unwrap_or(&doi);
		let mut md = Md::new(title);
		md.kv("Authors", str_of(paper, "authors"));
		if let Some(c) = str_of(paper, "author_corresponding") {
			let inst = str_of(paper, "author_corresponding_institution")
				.map_or_else(String::new, |n| format!(" ({n})"));
			md.kv_req("Corresponding Author", format_args!("{c}{inst}"));
		}
		md.kvs(paper, &[
			("Posted", "date"),
			("Category", "category"),
			("Version", "version"),
			("License", "license"),
		])
		.kv_req("DOI", format_args!("[{pdoi}](https://doi.org/{pdoi})"))
		.kv_req("Server", server_name);
		if let Some(pub_) = str_of(paper, "published") {
			md.fmt(format_args!("\n> **Published in journal:** [{pub_}](https://doi.org/{pub_})\n"));
		}
		md.hr_section(
			"Abstract",
			Some(str_of(paper, "abstract").unwrap_or("No abstract available.")),
		)
		.fmt(format_args!(
				"\n---\n\n## Links\n\n- [View on {server_name}](https://www.{server}.org/content/{pdoi})\n\
				 - [PDF](https://www.{server}.org/content/{pdoi}.full.pdf)\n"
			));
		if let Some(xml) = str_of(paper, "jatsxml") {
			md.fmt(format_args!("- [JATS XML]({xml})\n"));
		}
		md.done(server, title, format!("Fetched via {server_name} API"))
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({ "collection": [
			{
				"title": "AlphaFold Protein Structure Database", "authors": "Varadi M; Anyango S",
				"author_corresponding": "Mihaly Varadi", "author_corresponding_institution": "EMBL-EBI",
				"abstract": "AlphaFold DB provides open access to protein structure predictions.",
				"date": "2021-10-05", "category": "bioinformatics", "version": "1", "license": "cc_by",
				"jatsxml": "https://www.biorxiv.org/content/10.1101/2021.10.04.463034v1.full.xml",
				"server": "bioRxiv", "biorxiv_doi": "10.1101/2021.10.04.463034", "published": "10.1093/nar/gkac998"
			},
			{ "title": "AlphaFold Protein Structure Database (v2)", "version": "2",
			  "biorxiv_doi": "10.1101/2021.10.04.463034" }
		] })
	}

	#[test]
	fn a_preprint_reads_the_details_api() {
		let mut requests = Vec::new();
		let done = run("https://www.biorxiv.org/content/10.1101/2021.10.04.463034v1", |request| {
			requests.push(request.url.clone());
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(requests, [
			"https://api.biorxiv.org/details/biorxiv/10.1101/2021.10.04.463034/na/json"
		]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("biorxiv", Some("AlphaFold Protein Structure Database (v2)"))
		);
		assert_eq!(done.notes, ["Fetched via bioRxiv API"]);
		let md = &done.markdown;
		assert!(md.starts_with("# AlphaFold Protein Structure Database (v2)\n\n**Version:** 2\n**DOI:** [10.1101/2021.10.04.463034](https://doi.org/10.1101/2021.10.04.463034)\n**Server:** bioRxiv\n\n---\n\n## Abstract\n\nNo abstract available.\n"));
		assert!(md.contains("## Links\n\n- [View on bioRxiv](https://www.biorxiv.org/content/10.1101/2021.10.04.463034)\n- [PDF](https://www.biorxiv.org/content/10.1101/2021.10.04.463034.full.pdf)\n"));
		assert!(!md.contains("JATS XML"));
	}

	#[test]
	fn a_single_version_renders_every_metadata_line() {
		let single = json!({ "collection": [api()["collection"][0].clone()] });
		let done = run("https://biorxiv.org/content/10.1101/2021.10.04.463034.full", |_| {
			Fetched::json(&single)
		})
		.unwrap();
		let md = &done.markdown;
		assert!(md.contains(
			"**Authors:** Varadi M; Anyango S\n**Corresponding Author:** Mihaly Varadi (EMBL-EBI)\n"
		));
		assert!(md.contains(
			"**Posted:** 2021-10-05\n**Category:** bioinformatics\n**Version:** 1\n**License:** \
			 cc_by\n"
		));
		assert!(md.contains("\n> **Published in journal:** [10.1093/nar/gkac998](https://doi.org/10.1093/nar/gkac998)\n"));
		assert!(md.contains(
			"## Abstract\n\nAlphaFold DB provides open access to protein structure predictions.\n"
		));
		assert!(md.contains(
			"- [JATS XML](https://www.biorxiv.org/content/10.1101/2021.10.04.463034v1.full.xml)\n"
		));
	}

	#[test]
	fn medrxiv_urls_use_the_medrxiv_api() {
		let mut requests = Vec::new();
		let done = run("https://www.medrxiv.org/content/10.1101/2021.01.01.21249302v1", |request| {
			requests.push(request.url.clone());
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(requests, [
			"https://api.medrxiv.org/details/medrxiv/10.1101/2021.01.01.21249302/na/json"
		]);
		assert_eq!(done.method, "medrxiv");
		assert!(done.markdown.contains("**Server:** medRxiv"));
		assert_eq!(done.notes, ["Fetched via medRxiv API"]);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://www.biorxiv.org/about", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.test/content/10.1101/2021.10.04.463034", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(
			run("https://www.biorxiv.org/content/10.1101/2021.10.04.463034", |_| Fetched::status(404)),
			None
		);
		let empty = json!({ "collection": [] });
		assert_eq!(
			run("https://www.biorxiv.org/content/10.1101/2021.10.04.463034", |_| Fetched::json(
				&empty
			)),
			None
		);
	}
}
