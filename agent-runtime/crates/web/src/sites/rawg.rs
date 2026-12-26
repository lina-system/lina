//! RAWG (`rawg.io/games/<slug>`): game metadata from the RAWG API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, arr_of,
	helpers::{Md, fetch_json, host_segs, push_unique},
	html_to_markdown, segment, str_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "rawg", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["rawg.io", "www.rawg.io"])?;
	let slug = segs
		.get(1)
		.filter(|_| segs[0] == "games")?
		.trim()
		.to_owned();
	if slug.is_empty() {
		return None;
	}
	fetch_json(format!("https://api.rawg.io/api/games/{}", segment(&slug)), move |game, _| {
		(!requires_api_key(&game)).then(|| summary(&slug, &game).finish())?
	})
}

fn requires_api_key(game: &Value) -> bool {
	["detail", "error"]
		.into_iter()
		.filter_map(|k| str_of(game, k))
		.any(|text| {
			let s = text.to_ascii_lowercase();
			s.contains("api key") || s.contains("key is required") || s.contains("apikey")
		})
}

fn summary(slug: &str, game: &Value) -> Done {
	let title = str_of(game, "name").unwrap_or(slug);
	let mut md = Md::new(title);
	md.kv("Released", str_of(game, "released"))
		.kv(
			"Rating",
			game
				.get("rating")
				.and_then(Value::as_f64)
				.map(|r| format!("{r:.2} / 5")),
		)
		.list_kv(
			"Platforms",
			&unique_names(
				arr_of(game, "platforms")
					.iter()
					.filter_map(|e| str_of(e.get("platform")?, "name")),
			),
		)
		.list_kv(
			"Genres",
			&unique_names(
				arr_of(game, "genres")
					.iter()
					.filter_map(|e| str_of(e, "name")),
			),
		)
		.desc(Some(format_args!("**RAWG:** https://rawg.io/games/{}", segment(slug))));
	if let Some(desc) = description(game) {
		md.fmt(format_args!("## Description\n\n{desc}\n"));
	}
	Done::new(md.finish(), "rawg")
		.title(title)
		.note("Fetched via RAWG API")
}

fn unique_names<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
	let mut names = Vec::new();
	for value in values {
		push_unique(&mut names, value);
	}
	names
}

fn description(game: &Value) -> Option<String> {
	if let Some(raw) = str_of(game, "description_raw") {
		return Some(raw.to_owned());
	}
	let rendered = html_to_markdown(str_of(game, "description")?, None);
	let rendered = rendered.trim();
	(!rendered.is_empty()).then(|| rendered.to_owned())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_game_page_reads_the_api() {
		let mut requests = Vec::new();
		let done = run("https://rawg.io/games/grand-theft-auto-v", |request| {
			requests.push(request.url.clone());
			Fetched::json(&json!({
				"name": "Grand Theft Auto V", "released": "2013-09-17", "rating": 4.44,
				"platforms": [{ "platform": { "name": "PC" } }, { "platform": { "name": "PC" } }, { "platform": { "name": "PS4" } }],
				"genres": [{ "name": "Action" }, {}],
				"description": "<p>An <strong>open world</strong> game.</p>"
			}))
		})
		.unwrap();
		assert_eq!(requests, ["https://api.rawg.io/api/games/grand-theft-auto-v"]);
		assert_eq!((done.method, done.title.as_deref()), ("rawg", Some("Grand Theft Auto V")));
		let md = &done.markdown;
		assert!(md.starts_with("# Grand Theft Auto V\n\n**Released:** 2013-09-17\n**Rating:** 4.44 / 5\n**Platforms:** PC, PS4\n**Genres:** Action\n**RAWG:** https://rawg.io/games/grand-theft-auto-v\n\n## Description\n\nAn **open world** game.\n"));
		assert_eq!(done.notes, ["Fetched via RAWG API"]);
	}

	#[test]
	fn raw_description_text_wins_over_html() {
		let done = run("https://www.rawg.io/games/hades", |_| {
			Fetched::json(&json!({
				"name": "Hades", "description_raw": "Defy the god of the dead.",
				"description": "<p>ignored</p>"
			}))
		})
		.unwrap();
		assert!(
			done
				.markdown
				.ends_with("## Description\n\nDefy the god of the dead.\n")
		);
		assert!(!done.markdown.contains("ignored"));
	}

	#[test]
	fn a_key_requirement_and_api_failures_fall_through() {
		assert_eq!(
			run("https://rawg.io/games/hades", |_| {
				Fetched::json(&json!({ "detail": "API key is required" }))
			}),
			None
		);
		assert_eq!(run("https://rawg.io/search?q=hades", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://rawg.io/games/hades", |_| Fetched::status(500)), None);
	}
}
