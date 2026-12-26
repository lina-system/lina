//! CISA Known Exploited Vulnerabilities
//! (`cisa.gov/known-exploited-vulnerabilities-*` with a CVE id in the path or
//! query): the matching entry of the KEV feed.

use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json},
	str_of,
};

pub const SITE: Site = Site { name: "cisa-kev", open };

const KEV_FEED: &str =
	"https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.to_ascii_lowercase().ends_with("cisa.gov")
		|| !url
			.path()
			.to_ascii_lowercase()
			.contains("known-exploited-vulnerabilities")
	{
		return None;
	}
	let cve = find_cve(url.path()).or_else(|| find_cve(url.query().unwrap_or_default()))?;
	fetch_json(KEV_FEED, move |catalog, _| {
		let e = arr_of(&catalog, "vulnerabilities")
			.iter()
			.find(|e| str_of(e, "cveID").is_some_and(|id| id.eq_ignore_ascii_case(&cve)))?;
		let mut md = Md::new(str_of(e, "cveID").unwrap_or_default());
		md.desc(str_of(e, "vulnerabilityName"))
			.raw("## Metadata\n\n")
			.kvs(e, &[
				("Vendor", "vendorProject"),
				("Product", "product"),
				("Date Added", "dateAdded"),
				("Due Date", "dueDate"),
			])
			.section("Description", str_of(e, "shortDescription"))
			.section("Required Action", str_of(e, "requiredAction"))
			.nl()
			.done("cisa-kev", cve, "Fetched via CISA KEV feed")
	})
}

fn find_cve(text: &str) -> Option<String> {
	let b = text.as_bytes();
	for i in 0..b.len().saturating_sub(3) {
		if b[i..i + 4].eq_ignore_ascii_case(b"CVE-") {
			let y = b[i + 4..].iter().take_while(|c| c.is_ascii_digit()).count();
			if y == 4 && b.get(i + 8) == Some(&b'-') {
				let n = b[i + 9..]
					.iter()
					.take_while(|c| c.is_ascii_digit())
					.count()
					.min(7);
				if n >= 4 {
					return Some(text[i..i + 9 + n].to_ascii_uppercase());
				}
			}
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn catalog() -> Value {
		json!({
			"title": "CISA Catalog of Known Exploited Vulnerabilities",
			"count": 2,
			"vulnerabilities": [
				{
					"cveID": "CVE-2021-44228", "vendorProject": "Apache", "product": "Log4j2",
					"vulnerabilityName": "Apache Log4j2 Remote Code Execution Vulnerability",
					"shortDescription": "Apache Log4j2 contains a vulnerability allowing remote code execution.",
					"requiredAction": "Apply updates per vendor instructions.",
					"dateAdded": "2021-12-10", "dueDate": "2021-12-24"
				},
				{
					"cveID": "CVE-2017-0144", "vendorProject": "Microsoft", "product": "SMBv1 server",
					"vulnerabilityName": "EternalBlue", "shortDescription": "SMBv1 has a buffer overflow.",
					"requiredAction": "Apply updates.", "dateAdded": "2022-02-15", "dueDate": "2022-03-01"
				}
			]
		})
	}

	#[test]
	fn a_catalog_page_renders_the_entry_named_in_the_query() {
		let mut requests = Vec::new();
		let done = run(
			"https://www.cisa.gov/known-exploited-vulnerabilities-catalog?search_api_fulltext=CVE-2021-44228",
			|request| {
				requests.push(request.url.clone());
				Fetched::json(&catalog())
			},
		)
		.unwrap();
		assert_eq!(requests, [
			"https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("cisa-kev", Some("CVE-2021-44228")));
		assert_eq!(
			done.markdown,
			"# CVE-2021-44228\n\nApache Log4j2 Remote Code Execution Vulnerability\n\n## \
			 Metadata\n\n**Vendor:** Apache\n**Product:** Log4j2\n**Date Added:** 2021-12-10\n**Due \
			 Date:** 2021-12-24\n\n## Description\n\nApache Log4j2 contains a vulnerability allowing \
			 remote code execution.\n\n## Required Action\n\nApply updates per vendor \
			 instructions.\n\n"
		);
	}

	#[test]
	fn a_cve_in_the_path_is_matched_case_insensitively_against_the_feed() {
		let done = run("https://www.cisa.gov/known-exploited-vulnerabilities-catalog/cve-2017-0144", |request| {
			assert_eq!(request.url, "https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json");
			Fetched::json(&catalog())
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("CVE-2017-0144"));
		assert!(
			done.markdown.starts_with(
				"# CVE-2017-0144\n\nEternalBlue\n\n## Metadata\n\n**Vendor:** Microsoft\n"
			)
		);
	}

	#[test]
	fn other_pages_unknown_cves_and_failures_fall_through() {
		assert_eq!(
			run("https://www.cisa.gov/news-events/alerts/2021/12/10/apache-log4j", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(
			run("https://www.cisa.gov/known-exploited-vulnerabilities-catalog", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(
			run(
				"https://example.com/known-exploited-vulnerabilities-catalog?cve=CVE-2021-44228",
				|_| panic!("no fetch expected")
			),
			None
		);
		assert_eq!(
			run(
				"https://www.cisa.gov/known-exploited-vulnerabilities-catalog?cve=CVE-2021-44228",
				|_| Fetched::status(503)
			),
			None
		);
		assert_eq!(
			run(
				"https://www.cisa.gov/known-exploited-vulnerabilities-catalog?cve=CVE-2020-9999",
				|_| Fetched::json(&catalog())
			),
			None
		);
	}
}
