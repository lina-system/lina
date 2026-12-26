//! Stack Exchange network (`stackoverflow.com`, `superuser.com`,
//! `*.stackexchange.com`, ...). The question and its answers come from the
//! Stack Exchange API in two requests.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch,
	helpers::{Md, fetch_json, flag},
	html_to_markdown, i64_of, str_of, strs_of, u64_of, unix_date,
};

/// Registry entry.
pub const SITE: Site = Site { name: "stackoverflow", open };

const STANDALONE: &[(&str, &str)] = &[
	("stackoverflow.com", "stackoverflow"),
	("superuser.com", "superuser"),
	("serverfault.com", "serverfault"),
	("askubuntu.com", "askubuntu"),
	("mathoverflow.net", "mathoverflow"),
	("stackapps.com", "stackapps"),
];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let site = site_param(url.host_str()?)?;
	let id = question_id(url.path())?.to_owned();
	let base = format!("https://api.stackexchange.com/2.3/questions/{id}");
	let qs = format!("?order=desc&sort=votes&site={site}&filter=withbody");
	fetch_json(format!("{base}{qs}"), move |data, _| {
		let q = arr_of(&data, "items").first()?;
		let title = str_of(q, "title").unwrap_or("Untitled").to_owned();
		let mut md = question_markdown(q);
		fetch(Fetch::get(format!("{base}/answers{qs}")).accept_json(), move |reply, _| {
			if let Some(answers) = reply.json_value() {
				let items = arr_of(&answers, "items");
				if !items.is_empty() {
					md.raw("---\n\n## Answers\n\n");
					for a in items.iter().take(5) {
						let acc = if flag(a, "is_accepted") {
							" (Accepted)"
						} else {
							""
						};
						md.fmt(format_args!(
							"### Score: {}{acc} · by {}\n\n{}\n\n---\n\n",
							i64_of(a, "score").unwrap_or(0),
							owner_name(a),
							body(a)
						));
					}
				}
			}
			md.done("stackexchange", title, format!("Fetched via Stack Exchange API (site={site})"))
		})
	})
}

fn site_param(hostname: &str) -> Option<String> {
	let host = hostname.strip_prefix("www.").unwrap_or(hostname);
	if let Some((_, site)) = STANDALONE.iter().find(|(name, _)| *name == host) {
		return Some((*site).to_owned());
	}
	let sub = host.strip_suffix(".stackexchange.com")?;
	(!sub.is_empty()
		&& sub
			.bytes()
			.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
	.then(|| sub.to_owned())
}

fn question_id(path: &str) -> Option<&str> {
	path.split("/questions/").skip(1).find_map(|rest| {
		let end = rest
			.find(|c: char| !c.is_ascii_digit())
			.unwrap_or(rest.len());
		(end > 0).then_some(&rest[..end])
	})
}

fn question_markdown(q: &Value) -> Md {
	let mut md = Md::new(str_of(q, "title").unwrap_or("Untitled"));
	let answered = if flag(q, "is_answered") {
		" (Answered)"
	} else {
		""
	};
	md.fmt(format_args!(
		"**Score:** {} · **Answers:** {}{answered}\n**Tags:** {}\n**Asked by:** {} · \
		 {}\n\n---\n\n## Question\n\n{}\n\n",
		i64_of(q, "score").unwrap_or(0),
		u64_of(q, "answer_count").unwrap_or(0),
		strs_of(q, "tags").join(", "),
		owner_name(q),
		i64_of(q, "creation_date").map_or_else(String::new, unix_date),
		body(q)
	));
	md
}

fn body(item: &Value) -> String {
	str_of(item, "body").map_or_else(String::new, |html| html_to_markdown(html, None))
}

fn owner_name(item: &Value) -> &str {
	item
		.get("owner")
		.and_then(|o| str_of(o, "display_name"))
		.unwrap_or("[unknown]")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn question() -> serde_json::Value {
		json!({ "items": [{
			"title": "What is a NullPointerException?", "body": "<p>It is a <b>runtime</b> error.</p>",
			"score": 42, "owner": { "display_name": "Alice" }, "creation_date": 1_160_418_111,
			"tags": ["java", "exception"], "answer_count": 2, "is_answered": true
		}] })
	}

	fn answers() -> serde_json::Value {
		json!({ "items": [
			{ "body": "<p>Because you dereferenced <code>null</code>.</p>", "score": 100, "is_accepted": true,
			  "owner": { "display_name": "Bob" }, "creation_date": 1_160_419_000 },
			{ "body": "<p>See the spec.</p>", "score": 5, "is_accepted": false,
			  "owner": { "display_name": "Carol" }, "creation_date": 1_160_420_000 }
		] })
	}

	#[test]
	fn a_question_page_reads_the_question_then_its_answers() {
		let mut requests = Vec::new();
		let done = run(
			"https://stackoverflow.com/questions/218384/what-is-a-nullpointerexception",
			|request| {
				requests.push(request.url.clone());
				if request.url.contains("/answers?") {
					Fetched::json(&answers())
				} else {
					Fetched::json(&question())
				}
			},
		)
		.unwrap();
		assert_eq!(requests, [
			"https://api.stackexchange.com/2.3/questions/218384?order=desc&sort=votes&site=stackoverflow&filter=withbody",
			"https://api.stackexchange.com/2.3/questions/218384/answers?order=desc&sort=votes&site=stackoverflow&filter=withbody"
		]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("stackexchange", Some("What is a NullPointerException?"))
		);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# What is a NullPointerException?\n\n**Score:** 42 · **Answers:** 2 \
			 (Answered)\n**Tags:** java, exception\n**Asked by:** Alice · 2006-10-09\n\n"
		));
		assert!(
			md.contains("---\n\n## Question\n\nIt is a **runtime** error.\n\n---\n\n## Answers\n\n")
		);
		assert!(md.contains(
			"### Score: 100 (Accepted) · by Bob\n\nBecause you dereferenced `null`.\n\n---\n\n"
		));
		assert!(md.contains("### Score: 5 · by Carol\n\nSee the spec.\n"));
		assert_eq!(done.notes, ["Fetched via Stack Exchange API (site=stackoverflow)"]);
	}

	#[test]
	fn a_stackexchange_subdomain_and_an_answer_failure_still_render() {
		let done = run("https://unix.stackexchange.com/questions/131766/whitespace", |request| {
			if request.url.contains("/answers?") {
				Fetched::status(500)
			} else {
				assert_eq!(request.url, "https://api.stackexchange.com/2.3/questions/131766?order=desc&sort=votes&site=unix&filter=withbody");
				Fetched::json(&question())
			}
		})
		.unwrap();
		assert!(!done.markdown.contains("## Answers"));
		assert_eq!(done.notes, ["Fetched via Stack Exchange API (site=unix)"]);
	}

	#[test]
	fn other_urls_and_a_failed_question_fall_through() {
		for url in [
			"https://example.test/questions/218384",
			"https://stackoverflow.com/tags",
			"https://stackoverflow.com/questions/not-a-number/x",
		] {
			assert_eq!(run(url, |_| panic!("no fetch expected")), None, "{url}");
		}
		assert_eq!(run("https://stackoverflow.com/questions/218384", |_| Fetched::status(502)), None);
	}
}
