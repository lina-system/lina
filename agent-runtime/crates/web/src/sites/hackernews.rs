//! Hacker News (`news.ycombinator.com`). An item comes with its comment tree
//! from the Algolia HN API in one request; the front, newest and best listings
//! take their story ids from the Firebase API and the stories from one Algolia
//! batch query.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json, query_param},
	html_to_markdown, i64_of, str_of, u64_of, unix_datetime,
};

pub const SITE: Site = Site { name: "hackernews", open };

const FIREBASE: &str = "https://hacker-news.firebaseio.com/v0";
const ALGOLIA: &str = "https://hn.algolia.com/api/v1";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "news.ycombinator.com" {
		return None;
	}
	match url.path() {
		"/item" => {
			let id: u64 = query_param(url, "id")?.parse().ok()?;
			fetch_json(format!("{ALGOLIA}/items/{id}"), move |item, _| {
				let (title, mut md) = story(&item)?;
				md.done(
					"hackernews",
					title,
					format!("Fetched HN item {id} with top-level comments (depth 2)"),
				)
			})
		},
		"/" | "/news" => listing(
			"topstories",
			"Hacker News - Top Stories",
			"Fetched top 20 stories from HN front page",
		),
		"/newest" => listing("newstories", "Hacker News - New Stories", "Fetched top 20 new stories"),
		"/best" => {
			listing("beststories", "Hacker News - Best Stories", "Fetched top 20 best stories")
		},
		_ => None,
	}
}

fn visible(c: &Value) -> bool {
	str_of(c, "author").is_some() && str_of(c, "text").is_some()
}

fn count_comments(item: &Value) -> usize {
	arr_of(item, "children")
		.iter()
		.map(|c| usize::from(visible(c)) + count_comments(c))
		.sum()
}

fn time(item: &Value) -> String {
	i64_of(item, "created_at_i").map_or_else(|| "unknown time".to_owned(), unix_datetime)
}

fn story(item: &Value) -> Option<(String, Md)> {
	let author = str_of(item, "author")?;
	let title = str_of(item, "title").map_or_else(|| format!("Comment by {author}"), str::to_owned);
	let mut md = Md::new(&title);
	if let Some(link) = str_of(item, "url") {
		md.fmt(format_args!("**URL:** {link}\n\n"));
	}
	md.fmt(format_args!(
		"**Posted by:** {author} | **Score:** {} | **Time:** {}",
		u64_of(item, "points").unwrap_or(0),
		time(item)
	));
	let total = count_comments(item);
	if total > 0 {
		md.fmt(format_args!(" | **Comments:** {total}"));
	}
	md.raw("\n\n");
	if let Some(text) = str_of(item, "text") {
		md.fmt(format_args!("{}\n\n", html_to_markdown(text, None)));
	}
	let mut comments = arr_of(item, "children")
		.iter()
		.filter(|c| visible(c))
		.take(20)
		.peekable();
	if comments.peek().is_some() {
		md.raw("---\n\n## Comments\n\n");
	}
	for c in comments {
		write_comment(&mut md, c, "");
		for r in arr_of(c, "children").iter().filter(|c| visible(c)).take(10) {
			write_comment(&mut md, r, "  ");
		}
	}
	Some((title, md))
}

fn write_comment(md: &mut Md, c: &Value, indent: &str) {
	md.fmt(format_args!(
		"{indent}**{}** ({})\n",
		str_of(c, "author").unwrap_or("[deleted]"),
		time(c)
	));
	let text = str_of(c, "text").map_or_default(|h| html_to_markdown(h, None));
	for line in text.lines() {
		md.fmt(format_args!("{indent}{line}\n"));
	}
	md.nl();
}

fn listing(list: &'static str, title: &'static str, note: &'static str) -> Option<Action> {
	fetch_json(format!("{FIREBASE}/{list}.json"), move |data, _| {
		let ids: Vec<u64> = data
			.as_array()?
			.iter()
			.filter_map(Value::as_u64)
			.take(20)
			.collect();
		if ids.is_empty() {
			return None;
		}
		let tags: Vec<_> = ids.iter().map(|id| format!("story_{id}")).collect();
		let query = format!("{ALGOLIA}/search?tags=({})&hitsPerPage={}", tags.join(","), ids.len());
		fetch_json(query, move |data, _| {
			let hits = arr_of(&data, "hits");
			let mut md = Md::new(title);
			let mut rank = 0;
			for id in &ids {
				let Some(h) = hits.iter().find(|h| u64_of(h, "objectID") == Some(*id)) else {
					continue;
				};
				rank += 1;
				md.fmt(format_args!("{rank}. **{}**\n", str_of(h, "title").unwrap_or("(untitled)")));
				if let Some(u) = str_of(h, "url") {
					md.fmt(format_args!("   {u}\n"));
				}
				md.fmt(format_args!(
					"   {} points by {} | {}",
					u64_of(h, "points").unwrap_or(0),
					str_of(h, "author").unwrap_or("[deleted]"),
					time(h)
				));
				if let Some(n) = u64_of(h, "num_comments").filter(|n| *n > 0) {
					md.fmt(format_args!(" | {n} comments"));
				}
				md.fmt(format_args!("\n   https://news.ycombinator.com/item?id={id}\n\n"));
			}
			(rank > 0)
				.then(|| md.done("hackernews", title, note))
				.flatten()
		})
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_item_renders_with_two_levels_of_comments_in_one_request() {
		let tree = json!({
			"id": 1, "type": "story", "author": "pg", "title": "Y Combinator", "url": "http://ycombinator.com",
			"points": 57, "created_at_i": 1_160_418_111, "text": null,
			"children": [
				{ "author": "sama", "created_at_i": 1_160_419_000, "text": "<p>First comment</p><p>Second paragraph</p>",
				  "children": [
					{ "author": "pg", "created_at_i": 1_160_420_000, "text": "A reply",
					  "children": [{ "author": "deep", "text": "Too deep to show", "children": [] }] }
				  ] },
				{ "author": null, "text": null, "children": [] }
			]
		});
		let mut requests = Vec::new();
		let done = run("https://news.ycombinator.com/item?id=1", |request| {
			requests.push(request.url.clone());
			Fetched::json(&tree)
		})
		.unwrap();
		assert_eq!(requests, ["https://hn.algolia.com/api/v1/items/1"]);
		assert_eq!(done.method, "hackernews");
		assert_eq!(done.title.as_deref(), Some("Y Combinator"));
		let md = &done.markdown;
		assert!(md.starts_with("# Y Combinator\n\n**URL:** http://ycombinator.com\n\n"));
		assert!(md.contains(
			"**Posted by:** pg | **Score:** 57 | **Time:** 2006-10-09 18:21 UTC | **Comments:** 3"
		));
		assert!(md.contains("## Comments\n\n**sama** (2006-10-09 18:36 UTC)\nFirst comment"));
		assert!(md.contains("Second paragraph"));
		assert!(md.contains("  **pg** (") && md.contains("  A reply"));
		assert!(!md.contains("Too deep to show"));
	}

	#[test]
	fn a_listing_keeps_the_firebase_order() {
		let done = run("https://news.ycombinator.com/best", |request| {
			if request.url.ends_with("/beststories.json") {
				return Fetched::json(&json!([3, 1, 2]));
			}
			assert_eq!(
				request.url,
				"https://hn.algolia.com/api/v1/search?tags=(story_3,story_1,story_2)&hitsPerPage=3"
			);
			Fetched::json(&json!({ "hits": [
				{ "objectID": "1", "title": "First", "author": "a", "points": 10, "num_comments": 0, "created_at_i": 0 },
				{ "objectID": "3", "title": "Third", "url": "https://x.test/3", "author": "c", "points": 30, "num_comments": 4, "created_at_i": 0 }
			] }))
		})
		.unwrap();
		assert!(done.markdown.starts_with(
			"# Hacker News - Best Stories\n\n1. **Third**\n   https://x.test/3\n   30 points by c | 1970-01-01 00:00 UTC | 4 comments\n   https://news.ycombinator.com/item?id=3\n\n2. **First**\n"
		));
		assert_eq!(done.notes, ["Fetched top 20 best stories"]);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://news.ycombinator.com/user?id=pg", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://news.ycombinator.com/item?id=1", |_| Fetched::status(503)), None);
	}
}
