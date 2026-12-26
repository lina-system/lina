//! ORCID (`orcid.org/<id>`): the public record API gives the person's name,
//! biography, affiliations and up to 50 work titles in one request.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json, host_is, push_unique},
	str_of,
};

pub const SITE: Site = Site { name: "orcid", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["orcid.org", "www.orcid.org"]) {
		return None;
	}
	let orcid = url
		.path()
		.split('/')
		.find(|s| {
			let b = s.as_bytes();
			b.len() == 19
				&& b.iter().enumerate().all(|(i, &c)| match i {
					4 | 9 | 14 => c == b'-',
					18 => c.is_ascii_digit() || c.eq_ignore_ascii_case(&b'x'),
					_ => c.is_ascii_digit(),
				})
		})?
		.to_owned();
	fetch_json(format!("https://pub.orcid.org/v3.0/{orcid}/record"), move |rec, _| {
		let title = name_of(&rec).unwrap_or_else(|| "ORCID Profile".to_owned());
		let act = rec.get("activities-summary");
		let emp = affiliations(act, "employments", "employment-summary");
		let edu = affiliations(act, "educations", "education-summary");
		let mut md = Md::new(&title);
		md.kv_req("ORCID", &orcid)
			.kv_req("ORCID Profile", format_args!("https://orcid.org/{orcid}"))
			.section(
				"Biography",
				Some(
					rec.pointer("/person/biography")
						.and_then(|b| str_of(b, "content"))
						.unwrap_or("No biography available."),
				),
			)
			.h2("Affiliations");
		if emp.is_empty() && edu.is_empty() {
			md.raw("No affiliations available.\n");
		}
		let mut wrote = false;
		for (heading, list) in [("Employment", emp), ("Education", edu)] {
			if !list.is_empty() {
				if wrote {
					md.nl();
				}
				wrote = true;
				md.fmt(format_args!("### {heading}\n\n"));
				for line in list {
					md.fmt(format_args!("- {line}\n"));
				}
			}
		}
		let works = work_titles(act);
		if works.is_empty() {
			md.section("Works", Some("No works available."));
		} else {
			md.bullets("Works", &works);
		}
		md.done("orcid-api", title, "Fetched via ORCID Public API")
	})
}

fn nested<'a>(val: &'a Value, a: &str, b: &str) -> Option<&'a str> {
	str_of(val.get(a)?, b)
}

fn name_of(rec: &Value) -> Option<String> {
	let n = rec.pointer("/person/name")?;
	if let Some(c) = nested(n, "credit-name", "value") {
		return Some(c.to_owned());
	}
	match (nested(n, "given-names", "value"), nested(n, "family-name", "value")) {
		(Some(g), Some(f)) => Some(format!("{g} {f}")),
		(g, f) => g.or(f).map(str::to_owned),
	}
}

fn affiliations(act: Option<&Value>, container: &str, key: &str) -> Vec<String> {
	let Some(c) = act.and_then(|a| a.get(container)) else {
		return Vec::new();
	};
	let mut out: Vec<_> = arr_of(c, key)
		.iter()
		.filter_map(format_affiliation)
		.collect();
	for g in arr_of(c, "affiliation-group") {
		for s in arr_of(g, "summaries") {
			if let Some(formatted) = s.get(key).and_then(format_affiliation) {
				out.push(formatted);
			}
		}
	}
	out
}

fn format_affiliation(summary: &Value) -> Option<String> {
	let org = nested(summary, "organization", "name");
	let role = str_of(summary, "role-title");
	let dept = str_of(summary, "department-name");
	let label = org.or(role).or(dept)?;
	let mut details = Vec::new();
	if let Some(r) = role
		&& org.is_some()
	{
		details.push(r.to_owned());
	}
	if let Some(d) = dept {
		details.push(if org.is_some() {
			format!("Dept: {d}")
		} else if role.is_some() {
			d.to_owned()
		} else {
			String::new()
		});
	}
	details.retain(|d| !d.is_empty());
	if let Some(addr) = summary.pointer("/organization/address") {
		let loc: Vec<_> = ["city", "region", "country"]
			.into_iter()
			.filter_map(|k| str_of(addr, k))
			.collect();
		if !loc.is_empty() {
			details.push(format!("Location: {}", loc.join(", ")));
		}
	}
	let fmt_date = |field: &str| {
		let val = summary.get(field)?;
		let year = nested(val, "year", "value")?;
		Some(match (nested(val, "month", "value"), nested(val, "day", "value")) {
			(Some(month), Some(day)) => format!("{year}-{month:0>2}-{day:0>2}"),
			(Some(month), None) => format!("{year}-{month:0>2}"),
			_ => year.to_owned(),
		})
	};
	match (fmt_date("start-date"), fmt_date("end-date")) {
		(Some(a), Some(b)) => details.push(format!("Dates: {a} - {b}")),
		(Some(a), None) => details.push(format!("Dates: {a} - Present")),
		(None, Some(b)) => details.push(format!("Dates: Until {b}")),
		_ => {},
	}
	Some(if details.is_empty() {
		label.to_owned()
	} else {
		format!("{label} ({})", details.join("; "))
	})
}

fn work_titles(act: Option<&Value>) -> Vec<&str> {
	let Some(groups) = act.and_then(|a| a.get("works")).map(|w| arr_of(w, "group")) else {
		return Vec::new();
	};
	let mut titles = Vec::new();
	for g in groups {
		for s in arr_of(g, "work-summary") {
			if let Some(t) = s
				.pointer("/title/title/value")
				.and_then(Value::as_str)
				.map(str::trim)
				.filter(|s| !s.is_empty())
			{
				push_unique(&mut titles, t);
				if titles.len() >= 50 {
					return titles;
				}
			}
		}
	}
	titles
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn record() -> serde_json::Value {
		json!({
			"orcid-identifier": { "path": "0000-0002-1825-0097" },
			"person": {
				"name": { "given-names": { "value": "Josiah" }, "family-name": { "value": "Carberry" } },
				"biography": { "content": "  A fictional researcher.  " }
			},
			"activities-summary": {
				"employments": {
					"affiliation-group": [ { "summaries": [ { "employment-summary": {
						"organization": { "name": "Brown University", "address": { "city": "Providence", "region": "RI", "country": "US" } },
						"role-title": "Professor", "department-name": "Biology",
						"start-date": { "year": { "value": "2015" }, "month": { "value": "3" }, "day": { "value": "1" } }
					} } ] } ]
				},
				"educations": {
					"education-summary": [ {
						"organization": { "name": "MIT" },
						"department-name": "Physics",
						"end-date": { "year": { "value": "2010" } }
					} ]
				},
				"works": {
					"group": [
						{ "work-summary": [ { "title": { "title": { "value": "First Paper" } } } ] },
						{ "work-summary": [
							{ "title": { "title": { "value": "Second Paper" } } },
							{ "title": { "title": { "value": "First Paper" } } }
						] }
					]
				}
			}
		})
	}

	#[test]
	fn a_record_renders_person_affiliations_and_works() {
		let done = run("https://orcid.org/0000-0002-1825-0097", |request| {
			assert_eq!(request.url, "https://pub.orcid.org/v3.0/0000-0002-1825-0097/record");
			assert!(
				request
					.headers
					.iter()
					.any(|(name, value)| name == "Accept" && value == "application/json")
			);
			Fetched::json(&record())
		})
		.unwrap();
		assert_eq!(done.method, "orcid-api");
		assert_eq!(done.title.as_deref(), Some("Josiah Carberry"));
		assert_eq!(done.notes, ["Fetched via ORCID Public API"]);
		assert_eq!(
			done.markdown,
			"# Josiah Carberry\n\n**ORCID:** 0000-0002-1825-0097\n**ORCID Profile:** https://orcid.org/0000-0002-1825-0097\n\n\
			 ## Biography\n\nA fictional researcher.\n\n\
			 ## Affiliations\n\n### Employment\n\n\
			 - Brown University (Professor; Dept: Biology; Location: Providence, RI, US; Dates: 2015-03-01 - Present)\n\n\
			 ### Education\n\n- MIT (Dept: Physics; Dates: Until 2010)\n\n\
			 ## Works\n\n- First Paper\n- Second Paper\n"
		);
	}

	#[test]
	fn a_record_without_a_name_or_activity_says_so() {
		let done = run("https://www.orcid.org/0000-0002-1825-0097/record", |_| {
			Fetched::json(&json!({ "person": {}, "activities-summary": {} }))
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("ORCID Profile"));
		assert!(
			done
				.markdown
				.starts_with("# ORCID Profile\n\n**ORCID:** 0000-0002-1825-0097\n")
		);
		assert!(done.markdown.contains(
			"## Biography\n\nNo biography available.\n\n## Affiliations\n\nNo affiliations \
			 available.\n\n## Works\n\nNo works available.\n"
		));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://orcid.org/about", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.com/0000-0002-1825-0097", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://orcid.org/0000-0002-1825-0097", |_| Fetched::status(404)), None);
	}
}
