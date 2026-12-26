//! NVD (`nvd.nist.gov/vuln/detail/<CVE>`): the CVE record from the NVD 2.0 API,
//! with scores, weaknesses, affected CPEs and references.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of,
	helpers::{Md, fetch_json, flag, is_digits, push_unique, strip_prefix_icase},
	iso_date, str_of, strs_of,
};

pub const SITE: Site = Site { name: "nvd", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("nvd.nist.gov") {
		return None;
	}
	let path = url.path();
	let rest = path
		.char_indices()
		.find_map(|(i, _)| strip_prefix_icase(&path[i..], "/vuln/detail/"))?;
	let after_cve = strip_prefix_icase(rest, "CVE-")?;
	let (yr, seq_rest) = after_cve.split_once('-')?;
	let seq_len = seq_rest.bytes().take_while(u8::is_ascii_digit).count();
	if yr.len() != 4 || !is_digits(yr) || seq_len == 0 {
		return None;
	}
	let cve = format!("CVE-{yr}-{}", &seq_rest[..seq_len]);
	let api = format!("https://services.nvd.nist.gov/rest/json/cves/2.0?cveId={cve}");
	fetch_json(api, move |data, _| {
		let vuln = arr_of(&data, "vulnerabilities").first()?.get("cve")?;
		render(vuln)?.done("nvd", str_of(vuln, "id").unwrap_or_default(), "Fetched via NVD API")
	})
}

fn render(vuln: &Value) -> Option<Md> {
	let date = |k| str_of(vuln, k).and_then(iso_date).unwrap_or("");
	let mut md = Md::new(str_of(vuln, "id").unwrap_or_default());
	md.kv("Status", str_of(vuln, "vulnStatus"))
		.fmt(format_args!(
			"**Published:** {} · **Modified:** {}\n",
			date("published"),
			date("lastModified")
		));
	let desc = arr_of(vuln, "descriptions")
		.iter()
		.find(|e| str_of(e, "lang") == Some("en"))
		.and_then(|e| str_of(e, "value"));
	md.section("Description", desc);
	let metrics = vuln.get("metrics");
	let v31 = metrics.and_then(|m| arr_of(m, "cvssMetricV31").first());
	let v30 = metrics.and_then(|m| arr_of(m, "cvssMetricV30").first());
	let v2 = metrics.and_then(|m| arr_of(m, "cvssMetricV2").first());
	if v31.is_some() || v30.is_some() || v2.is_some() {
		md.h2("CVSS Scores");
	}
	for (lbl, metric, sev_key, full) in [
		("CVSS 3.1", v31, "baseSeverity", true),
		("CVSS 3.0", v30.filter(|_| v31.is_none()), "baseSeverity", false),
		("CVSS 2.0", v2, "severity", false),
	] {
		let Some(m) = metric else { continue };
		let d = m.get("cvssData")?;
		let sev = str_of(d, sev_key).map_or_else(String::new, |s| format!(" ({s})"));
		let score = f64_of(d, "baseScore").map_or_else(String::new, |v| format!("{v}"));
		md.fmt(format_args!(
			"### {lbl}\n\n- **Base Score:** {score}{sev}\n- **Vector:** `{}`\n",
			str_of(d, "vectorString").unwrap_or_default()
		));
		if full {
			for (l, k) in [("Exploitability", "exploitabilityScore"), ("Impact", "impactScore")] {
				if let Some(s) = m.get(k).and_then(Value::as_f64) {
					md.fmt(format_args!("- **{l}:** {s}\n"));
				}
			}
		}
		md.nl();
	}
	let weaknesses: Vec<_> = arr_of(vuln, "weaknesses")
		.iter()
		.flat_map(|w| arr_of(w, "description"))
		.filter(|e| str_of(e, "lang") == Some("en"))
		.filter_map(|e| str_of(e, "value"))
		.filter(|v| !matches!(*v, "NVD-CWE-Other" | "NVD-CWE-noinfo"))
		.collect();
	md.bullets("Weaknesses", &weaknesses);
	let mut cpes = Vec::new();
	for cfg in arr_of(vuln, "configurations") {
		for node in arr_of(cfg, "nodes") {
			for m in arr_of(node, "cpeMatch") {
				if flag(m, "vulnerable")
					&& let Some(c) = str_of(m, "criteria")
				{
					push_unique(&mut cpes, format!("`{c}`"));
				}
			}
		}
	}
	if !cpes.is_empty() {
		md.h2("Affected Products");
		for c in cpes.iter().take(20) {
			md.fmt(format_args!("- {c}\n"));
		}
		if cpes.len() > 20 {
			md.fmt(format_args!("\n[…{} CPEs elided…]\n", cpes.len() - 20));
		}
	}
	let refs = arr_of(vuln, "references");
	if !refs.is_empty() {
		md.h2("References");
		for r in refs.iter().take(15) {
			let tags = strs_of(r, "tags");
			let tail = if tags.is_empty() {
				String::new()
			} else {
				format!(" ({})", tags.join(", "))
			};
			md.fmt(format_args!("- {}{tail}\n", str_of(r, "url").unwrap_or_default()));
		}
		if refs.len() > 15 {
			md.fmt(format_args!("\n[…{} references elided…]\n", refs.len() - 15));
		}
	}
	Some(md)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_cve_page_renders_scores_weaknesses_products_and_references() {
		let data = json!({ "vulnerabilities": [{ "cve": {
			"id": "CVE-2021-44228", "vulnStatus": "Analyzed",
			"published": "2021-12-10T10:15:09.143Z", "lastModified": "2023-11-07T03:39:21.780Z",
			"descriptions": [{ "lang": "es", "value": "Spanish" }, { "lang": "en", "value": "Log4j RCE" }],
			"metrics": { "cvssMetricV31": [{ "cvssData": { "baseScore": 10.0, "baseSeverity": "CRITICAL",
				"vectorString": "CVSS:3.1/AV:N/AC:L" }, "exploitabilityScore": 3.9, "impactScore": 6.0 }] },
			"weaknesses": [{ "description": [
				{ "lang": "en", "value": "CWE-502" },
				{ "lang": "en", "value": "NVD-CWE-noinfo" }
			] }],
			"configurations": [{ "nodes": [{ "cpeMatch": [
				{ "criteria": "cpe:2.3:a:apache:log4j:*:*:*:*:*:*:*:*", "vulnerable": true },
				{ "criteria": "cpe:2.3:o:linux:kernel:*:*:*:*:*:*:*:*", "vulnerable": false }
			] }] }],
			"references": [{ "url": "https://logging.apache.org/log4j/2.x/security.html", "tags": ["Vendor Advisory"] }]
		} }] });
		let mut requests = Vec::new();
		let done = run("https://nvd.nist.gov/vuln/detail/cve-2021-44228", |request| {
			requests.push(request.url.clone());
			Fetched::json(&data)
		})
		.unwrap();
		assert_eq!(requests, [
			"https://services.nvd.nist.gov/rest/json/cves/2.0?cveId=CVE-2021-44228"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("nvd", Some("CVE-2021-44228")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# CVE-2021-44228\n\n**Status:** Analyzed\n**Published:** 2021-12-10 · **Modified:** \
			 2023-11-07\n\n## Description\n\nLog4j RCE\n\n"
		));
		assert!(md.contains(
			"### CVSS 3.1\n\n- **Base Score:** 10 (CRITICAL)\n- **Vector:** `CVSS:3.1/AV:N/AC:L`\n- \
			 **Exploitability:** 3.9\n- **Impact:** 6\n"
		));
		assert!(md.contains("## Weaknesses\n\n- CWE-502\n"));
		assert!(
			md.contains("## Affected Products\n\n- `cpe:2.3:a:apache:log4j:*:*:*:*:*:*:*:*`\n\n")
		);
		assert!(md.contains(
			"## References\n\n- https://logging.apache.org/log4j/2.x/security.html (Vendor \
			 Advisory)\n"
		));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://nvd.nist.gov/vuln/search/results?query=log4j", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(
			run("https://example.test/vuln/detail/CVE-2021-44228", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://nvd.nist.gov/vuln/detail/CVE-2021-44228", |_| Fetched::status(403)),
			None
		);
	}
}
