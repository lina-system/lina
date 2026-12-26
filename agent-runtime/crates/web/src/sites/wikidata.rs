//! Wikidata (`wikidata.org/wiki/Q…`): an entity's labels, description, aliases,
//! claims and notable Wikipedia sitelinks from the `EntityData` API, with the
//! referenced entities' labels resolved in one `wbgetentities` query.

use std::{cmp::Ordering, collections::HashMap};

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, arr_of, f64_of, fetch, format_number,
	helpers::{Md, is_digits, push_unique},
	segment, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "wikidata", open };

const NOTABLE_SITES: &[&str] = &["enwiki", "dewiki", "frwiki", "eswiki", "jawiki", "zhwiki"];
const PROPERTY_LABELS: &[(&str, &str)] = &[
	("P31", "Instance of"),
	("P279", "Subclass of"),
	("P17", "Country"),
	("P131", "Located in"),
	("P625", "Coordinates"),
	("P18", "Image"),
	("P154", "Logo"),
	("P571", "Founded"),
	("P576", "Dissolved"),
	("P169", "CEO"),
	("P112", "Founded by"),
	("P159", "Headquarters"),
	("P452", "Industry"),
	("P1128", "Employees"),
	("P2139", "Revenue"),
	("P856", "Website"),
	("P21", "Sex/Gender"),
	("P27", "Citizenship"),
	("P569", "Born"),
	("P570", "Died"),
	("P19", "Birthplace"),
	("P20", "Death place"),
	("P106", "Occupation"),
	("P108", "Employer"),
	("P69", "Educated at"),
	("P22", "Father"),
	("P25", "Mother"),
	("P26", "Spouse"),
	("P40", "Child"),
	("P166", "Award"),
	("P136", "Genre"),
	("P495", "Country of origin"),
	("P577", "Publication date"),
	("P50", "Author"),
	("P123", "Publisher"),
	("P364", "Original language"),
	("P86", "Composer"),
	("P57", "Director"),
	("P161", "Cast member"),
	("P170", "Creator"),
	("P178", "Developer"),
	("P275", "License"),
	("P306", "Operating system"),
	("P277", "Programming language"),
	("P348", "Version"),
	("P1566", "GeoNames ID"),
	("P214", "VIAF ID"),
	("P227", "GND ID"),
	("P213", "ISNI"),
	("P496", "ORCID"),
];

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("wikidata.org") {
		return None;
	}
	let qid = qid(url.path())?;
	fetch(
		Fetch::get(format!("https://www.wikidata.org/wiki/Special:EntityData/{qid}.json")),
		move |reply, _| {
			let data = reply.json_value()?;
			let entity = data.get("entities")?.get(&qid)?;
			let ids = referenced_entities(entity);
			if ids.is_empty() {
				return finish(&qid, entity, &HashMap::new());
			}
			let query = format!(
			"https://www.wikidata.org/w/api.php?action=wbgetentities&ids={}&props=labels&languages=en&format=json",
			ids.join("|")
		);
			fetch(Fetch::get(query), move |reply, _| {
				let labels: HashMap<String, String> = reply
					.json_value()
					.and_then(|d| d.get("entities")?.as_object().cloned())
					.into_iter()
					.flatten()
					.filter_map(|(id, e)| {
						Some((
							id,
							e.pointer("/labels/en/value")?
								.as_str()
								.filter(|l| !l.is_empty())?
								.to_owned(),
						))
					})
					.collect();
				finish(&qid, data.get("entities")?.get(&qid)?, &labels)
			})
		},
	)
}

fn finish(qid: &str, entity: &Value, labels: &HashMap<String, String>) -> Option<Action> {
	Done::new(render(qid, entity, labels), "wikidata")
		.note("Fetched via Wikidata EntityData API")
		.finish()
}

fn qid(path: &str) -> Option<String> {
	let lower = path.to_ascii_lowercase();
	let (at, len) = ["/wiki/", "/entity/"]
		.into_iter()
		.filter_map(|m| lower.find(m).map(|at| (at, m.len())))
		.min_by_key(|&(at, _)| at)?;
	let rest = &path[at + len..];
	if !matches!(rest.as_bytes().first(), Some(b'Q' | b'q')) {
		return None;
	}
	let n = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
	(n > 0).then(|| format!("Q{}", &rest[1..=n]))
}

fn wikibase_id(claim: &Value) -> Option<&str> {
	let dv = claim.get("mainsnak")?.get("datavalue")?;
	(dv.get("type")?.as_str()? == "wikibase-entityid")
		.then(|| dv.get("value")?.get("id")?.as_str())
		.flatten()
}

fn referenced_entities(entity: &Value) -> Vec<&str> {
	let mut ids = Vec::new();
	for list in entity
		.get("claims")
		.and_then(Value::as_object)
		.into_iter()
		.flat_map(|m| m.values())
	{
		for id in list
			.as_array()
			.into_iter()
			.flatten()
			.filter_map(wikibase_id)
		{
			push_unique(&mut ids, id);
			if ids.len() == 50 {
				return ids;
			}
		}
	}
	ids
}

fn localized<'a>(entity: &'a Value, key: &str) -> Option<&'a str> {
	let map = entity.get(key)?.as_object()?;
	map.get("en")
		.and_then(|e| e.get("value")?.as_str())
		.or_else(|| map.values().find_map(|e| e.get("value")?.as_str()))
}

fn prop_label(id: &str) -> &str {
	PROPERTY_LABELS
		.iter()
		.find(|(k, _)| *k == id)
		.map_or(id, |(_, l)| l)
}

fn is_known(line: &str) -> bool {
	line
		.strip_prefix("- **")
		.and_then(|r| r.split_once(":**"))
		.is_some_and(|(label, _)| PROPERTY_LABELS.iter().any(|(_, name)| *name == label))
}

fn render(qid: &str, entity: &Value, labels: &HashMap<String, String>) -> String {
	let mut md = Md::new(format_args!("{} ({qid})", localized(entity, "labels").unwrap_or(qid)));
	if let Some(d) = localized(entity, "descriptions").filter(|s| !s.is_empty()) {
		md.fmt(format_args!("*{d}*\n\n"));
	}
	let aliases: Vec<_> = arr_of(entity.get("aliases").unwrap_or(&Value::Null), "en")
		.iter()
		.filter_map(|a| a.get("value")?.as_str())
		.collect();
	if !aliases.is_empty() {
		md.fmt(format_args!("**Also known as:** {}\n\n", aliases.join(", ")));
	}
	let sitelinks = entity.get("sitelinks").and_then(Value::as_object);
	if let Some(n) = sitelinks.map(serde_json::Map::len).filter(|&n| n > 0) {
		md.fmt(format_args!("**Wikipedia articles:** {} languages\n\n", format_number(n as f64)));
	}
	if let Some(claims) = entity
		.get("claims")
		.and_then(Value::as_object)
		.filter(|c| !c.is_empty())
	{
		md.raw("## Properties\n\n");
		let mut lines = Vec::new();
		for (prop, list) in claims {
			let mut vals = Vec::new();
			for claim in list.as_array().into_iter().flatten() {
				if claim.get("rank").and_then(Value::as_str) != Some("deprecated")
					&& let Some(v) = claim_value(claim, labels).filter(|v| !v.is_empty())
				{
					push_unique(&mut vals, v);
				}
			}
			if vals.is_empty() {
				continue;
			}
			let over = if vals.len() > 10 {
				format!(" […{} values elided…]", vals.len() - 10)
			} else {
				String::new()
			};
			lines.push(format!(
				"- **{}:** {}{over}",
				prop_label(prop),
				vals.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
			));
		}
		lines.sort_by(|a, b| match (is_known(a), is_known(b)) {
			(true, false) => Ordering::Less,
			(false, true) => Ordering::Greater,
			_ => a.cmp(b),
		});
		md.raw(
			&lines
				.iter()
				.take(50)
				.cloned()
				.collect::<Vec<_>>()
				.join("\n"),
		);
		if lines.len() > 50 {
			md.fmt(format_args!("\n\n[…{} properties elided…]", lines.len() - 50));
		}
		md.nl();
	}
	if let Some(sitelinks) = sitelinks {
		let links: Vec<_> = NOTABLE_SITES
			.iter()
			.filter_map(|site| {
				let title = sitelinks.get(*site)?.get("title")?.as_str()?;
				let lang = site.strip_suffix("wiki").unwrap_or(*site);
				Some(format!(
					"[{}](https://{lang}.wikipedia.org/wiki/{})",
					lang.to_uppercase(),
					segment(title)
				))
			})
			.collect();
		if !links.is_empty() {
			md.fmt(format_args!("\n## Wikipedia Links\n\n{}\n", links.join(" · ")));
		}
	}
	md.finish()
}

fn claim_value(claim: &Value, labels: &HashMap<String, String>) -> Option<String> {
	let snak = claim.get("mainsnak")?;
	if snak.get("snaktype")?.as_str()? != "value" {
		return None;
	}
	let dv = snak.get("datavalue")?;
	let v = dv.get("value")?;
	match dv.get("type")?.as_str()? {
		"wikibase-entityid" => {
			let id = v.get("id")?.as_str()?;
			Some(labels.get(id).cloned().unwrap_or_else(|| id.to_owned()))
		},
		"string" => Some(v.as_str()?.to_owned()),
		"time" => Some(time_text(v.get("time")?.as_str()?, u64_of(v, "precision").unwrap_or(0))),
		"quantity" => {
			let amount = v.get("amount")?.as_str()?;
			let amount = amount.strip_prefix('+').unwrap_or(amount);
			let unit = v
				.get("unit")
				.and_then(Value::as_str)
				.and_then(|u| {
					let at = u.rfind('Q')?;
					is_digits(&u[at + 1..]).then_some(&u[at..])
				})
				.and_then(|id| labels.get(id));
			Some(unit.map_or_else(|| amount.to_owned(), |u| format!("{amount} {u}")))
		},
		"monolingualtext" => Some(v.get("text")?.as_str()?.to_owned()),
		"globecoordinate" => {
			Some(format!("{:.4}, {:.4}", f64_of(v, "latitude")?, f64_of(v, "longitude")?))
		},
		_ => None,
	}
}

fn time_text(time: &str, precision: u64) -> String {
	let (sign, rest) = match time.strip_prefix('-') {
		Some(r) => (-1, r),
		None => (1, time.strip_prefix('+').unwrap_or(time)),
	};
	let mut parts = rest.split('-');
	let (Some(y), Some(m), Some(d)) =
		(parts.next(), parts.next().and_then(|s| s.get(..2)), parts.next().and_then(|s| s.get(..2)))
	else {
		return time.to_owned();
	};
	if !is_digits(y) || !is_digits(m) || !is_digits(d) {
		return time.to_owned();
	}
	let year = y.parse::<i64>().unwrap_or(0) * sign;
	let era = if year < 0 { " BCE" } else { "" };
	let year = year.abs();
	if precision >= 11 {
		format!("{d}/{m}/{year}{era}")
	} else if precision >= 10 {
		format!("{m}/{year}{era}")
	} else {
		format!("{year}{era}")
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_entity_reads_its_claims_and_resolves_referenced_labels() {
		let entity = json!({
			"entities": { "Q312": {
				"type": "item", "id": "Q312",
				"labels": { "en": { "language": "en", "value": "Apple Inc." } },
				"descriptions": { "en": { "language": "en", "value": "American technology company" } },
				"aliases": { "en": [{ "language": "en", "value": "Apple" }] },
				"claims": {
					"P31": [{ "mainsnak": { "snaktype": "value", "property": "P31",
						"datavalue": { "type": "wikibase-entityid", "value": { "entity-type": "item", "id": "Q4830453", "numeric-id": 4830453 } } }, "rank": "normal" }],
					"P571": [{ "mainsnak": { "snaktype": "value", "property": "P571",
						"datavalue": { "type": "time", "value": { "time": "+1976-04-01T00:00:00Z", "precision": 11 } } }, "rank": "normal" }],
					"P856": [{ "mainsnak": { "snaktype": "value", "property": "P856",
						"datavalue": { "type": "string", "value": "https://www.apple.com" } }, "rank": "normal" }],
					"P625": [{ "mainsnak": { "snaktype": "value", "property": "P625",
						"datavalue": { "type": "globecoordinate", "value": { "latitude": 37.33182, "longitude": -122.03118, "precision": 0.0001 } } }, "rank": "normal" }]
				},
				"sitelinks": { "enwiki": { "site": "enwiki", "title": "Apple Inc." }, "dewiki": { "site": "dewiki", "title": "Apple" } }
			} }
		});
		let mut requests = Vec::new();
		let done = run("https://www.wikidata.org/wiki/Q312", |request| {
			requests.push(request.url.clone());
			if request.url.contains("Special:EntityData") {
				Fetched::json(&entity)
			} else {
				Fetched::json(
					&json!({ "entities": { "Q4830453": { "labels": { "en": { "value": "business" } } } } }),
				)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://www.wikidata.org/wiki/Special:EntityData/Q312.json",
			"https://www.wikidata.org/w/api.php?action=wbgetentities&ids=Q4830453&props=labels&languages=en&format=json"
		]);
		assert_eq!(done.method, "wikidata");
		assert_eq!(done.notes, ["Fetched via Wikidata EntityData API"]);
		assert_eq!(
			done.markdown,
			"# Apple Inc. (Q312)\n\n*American technology company*\n\n**Also known as:** Apple\n\n**Wikipedia articles:** 2 languages\n\n## Properties\n\n- **Coordinates:** 37.3318, -122.0312\n- **Founded:** 01/04/1976\n- **Instance of:** business\n- **Website:** https://www.apple.com\n\n## Wikipedia Links\n\n[EN](https://en.wikipedia.org/wiki/Apple%20Inc.) · [DE](https://de.wikipedia.org/wiki/Apple)\n"
		);
	}

	#[test]
	fn an_entity_without_claims_still_links_its_wikis() {
		let done = run("https://www.wikidata.org/entity/Q2", |_| {
			Fetched::json(&json!({
				"entities": { "Q2": { "labels": { "en": { "value": "Earth" } },
					"sitelinks": { "zhwiki": { "title": "地球" } } } }
			}))
		})
		.unwrap();
		assert_eq!(
			done.markdown,
			"# Earth (Q2)\n\n**Wikipedia articles:** 1 languages\n\n\n## Wikipedia Links\n\n[ZH](https://zh.wikipedia.org/wiki/%E5%9C%B0%E7%90%83)\n"
		);
	}

	#[test]
	fn other_urls_and_api_failures_fall_through() {
		assert_eq!(
			run("https://www.wikidata.org/wiki/Special:EntityData/Q312.json", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(run("https://example.com/wiki/Q312", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://www.wikidata.org/wiki/Q312", |_| Fetched::status(404)), None);
	}
}
