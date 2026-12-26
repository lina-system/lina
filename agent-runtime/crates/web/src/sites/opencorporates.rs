//! `OpenCorporates` (`opencorporates.com/companies/<jurisdiction>/<number>`):
//! the company record from the v0.4 API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, arr_of,
	helpers::{Md, decode_lossy, fetch_json, flag, strip_prefix_icase},
	str_of,
};

pub const SITE: Site = Site { name: "opencorporates", open };

const MAX_FORMER: usize = 10;

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("opencorporates.com") {
		return None;
	}
	let mut segs = strip_prefix_icase(url.path(), "/companies/")?.split('/');
	let (jur, num) = (decode_lossy(segs.next()?), decode_lossy(segs.next()?));
	if jur.is_empty() || num.is_empty() {
		return None;
	}
	fetch_json(
		format!("https://api.opencorporates.com/v0.4/companies/{jur}/{num}"),
		move |data, _| {
			let co = data.pointer("/results/company")?;
			let mut done = Done::new(render(co)?, "opencorporates")
				.title(str_of(co, "name").unwrap_or_default())
				.note("Fetched via OpenCorporates API");
			done.url = str_of(co, "opencorporates_url").map(str::to_owned);
			done.finish()
		},
	)
}

fn render(co: &Value) -> Option<String> {
	let mut md = Md::new(str_of(co, "name").unwrap_or_default());
	md.raw("| Field | Value |\n|-------|-------|\n")
		.fmt(format_args!(
			"| **Company Number** | {} |\n| **Jurisdiction** | {} |\n",
			str_of(co, "company_number").unwrap_or_default(),
			str_of(co, "jurisdiction_code")?.to_uppercase()
		));
	for (label, key) in [
		("Status", "current_status"),
		("Company Type", "company_type"),
		("Incorporated", "incorporation_date"),
		("Dissolved", "dissolution_date"),
	] {
		if let Some(v) = str_of(co, key) {
			md.fmt(format_args!("| **{label}** | {v} |\n"));
		}
	}
	if let Some(b) = str_of(co, "branch") {
		let st = str_of(co, "branch_status").map_or_else(String::new, |s| format!(" ({s})"));
		md.fmt(format_args!("| **Branch** | {b}{st} |\n"));
	}
	if let Some(n) =
		str_of(co, "native_company_number").filter(|n| Some(*n) != str_of(co, "company_number"))
	{
		md.fmt(format_args!("| **Native Number** | {n} |\n"));
	}
	if let Some(full) = str_of(co, "registered_address_in_full") {
		md.section("Registered Address", Some(full));
	} else if let Some(addr) = co.get("registered_address") {
		let parts: Vec<_> = ["street_address", "locality", "region", "postal_code", "country"]
			.into_iter()
			.filter_map(|k| str_of(addr, k))
			.collect();
		md.section("Registered Address", (!parts.is_empty()).then(|| parts.join(", ")));
	}
	if let Some(name) = str_of(co, "agent_name") {
		let body = str_of(co, "agent_address")
			.map_or_else(|| format!("**{name}**"), |a| format!("**{name}**\n{a}"));
		md.section("Registered Agent", Some(body));
	}
	write_officers(co, &mut md);
	let codes: Vec<_> = arr_of(co, "industry_codes")
		.iter()
		.map(|c| {
			let mut s = format!("**{}**", str_of(c, "code").unwrap_or_default());
			if let Some(d) = str_of(c, "description") {
				s.push_str(": ");
				s.push_str(d);
			}
			if let Some(sc) = str_of(c, "code_scheme_name") {
				s.push_str(" (");
				s.push_str(sc);
				s.push(')');
			}
			s
		})
		.collect();
	md.bullets("Industry Codes", &codes);
	let ids: Vec<_> = arr_of(co, "identifiers")
		.iter()
		.map(|i| {
			let name = str_of(i, "identifier_system_name")
				.or_else(|| str_of(i, "identifier_system_code"))
				.unwrap_or_default();
			format!("**{name}**: {}", str_of(i, "identifier_uid").unwrap_or_default())
		})
		.collect();
	md.bullets("Identifiers", &ids);
	for (arr, heading, key, fmt_tail) in [
		("previous_names", "Previous Names", "con_date", true),
		("alternative_names", "Alternative Names", "type", false),
	] {
		let items: Vec<_> = arr_of(co, arr)
			.iter()
			.map(|n| {
				let base = str_of(n, "company_name").unwrap_or_default();
				match str_of(n, key) {
					Some(t) if fmt_tail => format!("{base} (until {t})"),
					Some(t) => format!("{base} ({t})"),
					None => base.to_owned(),
				}
			})
			.collect();
		md.bullets(heading, &items);
	}
	md.raw("\n---\n\n");
	if let Some(pub_) = co.get("source").and_then(|s| str_of(s, "publisher")) {
		md.fmt(format_args!("**Source:** {pub_}"));
		if let Some(u) = co.get("source").and_then(|s| str_of(s, "url")) {
			md.fmt(format_args!(" ([registry]({u}))"));
		}
		md.nl();
	}
	md.kv("Official Registry", str_of(co, "registry_url"))
		.kv("Data Retrieved", str_of(co, "retrieved_at"));
	Some(md.finish())
}

fn write_officers(co: &Value, md: &mut Md) {
	let (active, former): (Vec<_>, Vec<_>) = arr_of(co, "officers")
		.iter()
		.filter_map(|e| e.get("officer"))
		.partition(|o| !flag(o, "inactive") && str_of(o, "end_date").is_none());
	let active_lines: Vec<_> = active
		.iter()
		.map(|o| {
			let mut s = format!("**{}**", str_of(o, "name").unwrap_or_default());
			for (k, p, suf) in [
				("position", " - ", ""),
				("start_date", " (since ", ")"),
				("occupation", " [", "]"),
				("nationality", " (", ")"),
			] {
				if let Some(v) = str_of(o, k) {
					s.push_str(p);
					s.push_str(v);
					s.push_str(suf);
				}
			}
			s
		})
		.collect();
	md.bullets_counted("Current Officers", &active_lines);
	if !former.is_empty() {
		let items: Vec<_> = former
			.iter()
			.take(MAX_FORMER)
			.map(|o| {
				let mut s = format!("**{}**", str_of(o, "name").unwrap_or_default());
				if let Some(p) = str_of(o, "position") {
					s.push_str(" - ");
					s.push_str(p);
				}
				match (str_of(o, "start_date"), str_of(o, "end_date")) {
					(Some(a), Some(b)) => {
						s.push_str(" (");
						s.push_str(a);
						s.push_str(" to ");
						s.push_str(b);
						s.push(')');
					},
					(None, Some(b)) => {
						s.push_str(" (until ");
						s.push_str(b);
						s.push(')');
					},
					_ => {},
				}
				s
			})
			.collect();
		md.fmt(format_args!("\n## Former Officers ({})\n\n", former.len()));
		for line in items {
			md.fmt(format_args!("- {line}\n"));
		}
		if former.len() > MAX_FORMER {
			md.fmt(format_args!("\n[…{} former officers elided…]\n", former.len() - MAX_FORMER));
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_company_page_renders_table_officers_and_source() {
		let data = json!({ "api_version": "0.4", "results": { "company": {
			"name": "Apple Inc", "company_number": "2927442", "jurisdiction_code": "us_de",
			"incorporation_date": "1977-01-03", "company_type": "Corporation", "current_status": "Active",
			"registered_address_in_full": "1 Infinite Loop, Cupertino, CA 95014",
			"opencorporates_url": "https://opencorporates.com/companies/us_de/2927442",
			"source": { "publisher": "Delaware Division of Corporations", "url": "https://icis.corp.delaware.gov" },
			"officers": [
				{ "officer": { "name": "Tim Cook", "position": "CEO", "start_date": "2011-08-24" } },
				{ "officer": { "name": "Steve Jobs", "position": "CEO", "start_date": "1997", "end_date": "2011" } }
			],
			"industry_codes": [{ "code": "3571", "description": "Electronic Computers", "code_scheme_name": "SIC" }],
			"identifiers": [{ "identifier_system_code": "lei", "identifier_uid": "HWUPKR0MPOU8FGXBT394" }]
		} } });
		let mut requests = Vec::new();
		let done = run("https://opencorporates.com/companies/us_de/2927442", |request| {
			requests.push(request.url.clone());
			Fetched::json(&data)
		})
		.unwrap();
		assert_eq!(requests, ["https://api.opencorporates.com/v0.4/companies/us_de/2927442"]);
		assert_eq!((done.method, done.title.as_deref()), ("opencorporates", Some("Apple Inc")));
		assert_eq!(done.url.as_deref(), Some("https://opencorporates.com/companies/us_de/2927442"));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Apple Inc\n\n| Field | Value |\n|-------|-------|\n| **Company Number** | 2927442 \
			 |\n| **Jurisdiction** | US_DE |\n| **Status** | Active |\n| **Company Type** | \
			 Corporation |\n| **Incorporated** | 1977-01-03 |\n\n## Registered Address\n\n1 Infinite \
			 Loop, Cupertino, CA 95014\n\n"
		));
		assert!(
			md.contains("## Current Officers (1)\n\n- **Tim Cook** - CEO (since 2011-08-24)\n\n")
		);
		assert!(md.contains("## Former Officers (1)\n\n- **Steve Jobs** - CEO (1997 to 2011)\n\n"));
		assert!(md.contains("## Industry Codes\n\n- **3571**: Electronic Computers (SIC)\n"));
		assert!(md.contains("## Identifiers\n\n- **lei**: HWUPKR0MPOU8FGXBT394\n"));
		assert!(md.ends_with("**Source:** Delaware Division of Corporations ([registry](https://icis.corp.delaware.gov))\n"));
	}

	#[test]
	fn the_registered_address_can_be_assembled_from_parts() {
		let data = json!({ "results": { "company": {
			"name": "Example Ltd", "company_number": "1", "jurisdiction_code": "gb",
			"registered_address": { "street_address": "1 High Street", "locality": "London", "country": "United Kingdom" }
		} } });
		let done =
			run("https://opencorporates.com/companies/gb/1", |_| Fetched::json(&data)).unwrap();
		assert!(
			done
				.markdown
				.contains("## Registered Address\n\n1 High Street, London, United Kingdom\n\n")
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://opencorporates.com/about", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://opencorporates.com/companies/us_de/2927442", |_| Fetched::status(500)),
			None
		);
	}
}
