//! Lobste.rs: a story with its comment tree, and the front, newest and tag
//! listings, from the site's JSON API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch, helpers::Md, i64_of, iso_date, str_of, strs_of,
	u64_of,
};

pub const SITE: Site = Site { name: "lobsters", open };

const NOTE: &str = "Fetched via Lobste.rs JSON API";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("lobste.rs") {
		return None;
	}
	let path = url.path();
	if let Some(id) = path
		.strip_prefix("/s/")
		.and_then(|r| r.split('/').next())
		.filter(|s| !s.is_empty())
	{
		return fetch(Fetch::get(format!("https://lobste.rs/s/{id}.json")), |reply, _| {
			story_page(&reply.json_value()?)
		});
	}
	let (api, title) = match path {
		"/" => ("https://lobste.rs/hottest.json".to_owned(), "Lobste.rs Front Page".to_owned()),
		"/newest" => ("https://lobste.rs/newest.json".to_owned(), "Lobste.rs Newest".to_owned()),
		_ => {
			let tag = path
				.strip_prefix("/t/")?
				.split('/')
				.next()
				.filter(|s| !s.is_empty())?;
			(format!("https://lobste.rs/t/{tag}.json"), format!("Lobste.rs Tag: {tag}"))
		},
	};
	fetch(Fetch::get(api), move |reply, _| {
		let data = reply.json_value()?;
		let mut md = Md::new(&title);
		for s in data.as_array()?.iter().take(20) {
			md.fmt(format_args!(
				"- **{}** ({} pts, {} comments)\n  by {}",
				str_of(s, "title").unwrap_or_default(),
				i64_of(s, "score").unwrap_or(0),
				u64_of(s, "comment_count").unwrap_or(0),
				str_of(s, "submitter_user").unwrap_or_default(),
			));
			let tags = strs_of(s, "tags");
			if !tags.is_empty() {
				md.fmt(format_args!(" · [{}]", tags.join(", ")));
			}
			md.nl();
			if let Some(u) = str_of(s, "url") {
				md.fmt(format_args!("  {u}\n"));
			}
			md.fmt(format_args!(
				"  https://lobste.rs/s/{}\n\n",
				str_of(s, "short_id").unwrap_or_default()
			));
		}
		md.done("lobsters", title, NOTE)
	})
}

fn story_page(s: &Value) -> Option<Action> {
	let title = str_of(s, "title").unwrap_or_default();
	let mut md = Md::new(title);
	md.fmt(format_args!(
		"**{}** · {} points · {} comments",
		str_of(s, "submitter_user").unwrap_or_default(),
		i64_of(s, "score").unwrap_or(0),
		u64_of(s, "comment_count").unwrap_or(0),
	));
	let tags = strs_of(s, "tags");
	if !tags.is_empty() {
		md.fmt(format_args!(" · [{}]", tags.join(", ")));
	}
	md.fmt(format_args!(
		"\n*{}*\n\n",
		str_of(s, "created_at")
			.and_then(iso_date)
			.unwrap_or_default()
	));
	if let Some(d) = str_of(s, "description") {
		md.fmt(format_args!("---\n\n{d}\n\n"));
	} else if let Some(u) = str_of(s, "url") {
		md.fmt(format_args!("**Link:** {u}\n\n"));
	}
	let comments = arr_of(s, "comments");
	if !comments.is_empty() {
		md.raw("---\n\n## Comments\n\n");
		write_comments(comments, &mut md);
	}
	md.done("lobsters", title, NOTE)
}

fn write_comments(comments: &[Value], md: &mut Md) {
	for c in comments {
		let level = u64_of(c, "indent_level").unwrap_or(0);
		if level >= 5 {
			continue;
		}
		let indent = "  ".repeat(level as usize);
		md.fmt(format_args!(
			"{indent}### {} · {} points\n\n",
			str_of(c, "commenting_user").unwrap_or_default(),
			i64_of(c, "score").unwrap_or(0),
		));
		for line in c["comment"].as_str().unwrap_or_default().split('\n') {
			md.fmt(format_args!("{indent}{line}\n"));
		}
		md.nl();
		write_comments(arr_of(c, "comments"), md);
		md.fmt(format_args!("{indent}---\n\n"));
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_story_renders_with_nested_comments() {
		let mut requests = Vec::new();
		let done = run("https://lobste.rs/s/abc123", |request| {
			requests.push(request.url.clone());
			Fetched::json(&json!({
				"short_id": "abc123", "title": "A Story", "url": "https://example.test/a",
				"submitter_user": "alice", "score": 10, "comment_count": 2,
				"created_at": "2024-01-02T03:04:05.000Z", "tags": ["programming", "rust"],
				"comments": [
					{ "short_id": "c1", "comment": "First\nsecond", "commenting_user": "bob", "score": 3,
					  "created_at": "2024-01-02T04:00:00Z", "indent_level": 0,
					  "comments": [{ "short_id": "c2", "comment": "reply", "commenting_user": "carol", "score": 1,
										  "created_at": "2024-01-02T05:00:00Z", "indent_level": 1 }] },
					{ "short_id": "c9", "comment": "too deep", "commenting_user": "dave", "score": 0,
					  "created_at": "2024-01-02T06:00:00Z", "indent_level": 5 }
				]
			}))
		})
		.unwrap();
		assert_eq!(requests, ["https://lobste.rs/s/abc123.json"]);
		assert_eq!((done.method, done.title.as_deref()), ("lobsters", Some("A Story")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# A Story\n\n**alice** · 10 points · 2 comments · [programming, rust]\n*2024-01-02*\n\n"
		));
		assert!(md.contains("**Link:** https://example.test/a\n\n---\n\n## Comments\n\n"));
		assert!(md.contains("### bob · 3 points\n\nFirst\nsecond\n\n"));
		assert!(md.contains("  ### carol · 1 points\n\n  reply\n\n  ---\n\n"));
		assert!(md.contains("---\n\n"));
		assert!(!md.contains("too deep"));
	}

	#[test]
	fn listings_use_the_front_newest_and_tag_feeds() {
		let front = run("https://lobste.rs/", |request| {
			assert_eq!(request.url, "https://lobste.rs/hottest.json");
			Fetched::json(&json!([
				{ "short_id": "a1", "title": "First", "url": "https://example.test/1", "submitter_user": "alice",
				  "score": 5, "comment_count": 2, "created_at": "2024-01-02T00:00:00Z", "tags": [] },
				{ "short_id": "a2", "title": "Second", "submitter_user": "bob", "score": 1, "comment_count": 0,
				  "created_at": "2024-01-02T00:00:00Z", "tags": ["rust"] }
			]))
		})
		.unwrap();
		assert_eq!(front.title.as_deref(), Some("Lobste.rs Front Page"));
		assert_eq!(
			front.markdown,
			"# Lobste.rs Front Page\n\n\
			 - **First** (5 pts, 2 comments)\n  by alice\n  https://example.test/1\n  https://lobste.rs/s/a1\n\n\
			 - **Second** (1 pts, 0 comments)\n  by bob · [rust]\n  https://lobste.rs/s/a2\n\n"
		);

		let tag = run("https://lobste.rs/t/programming", |request| {
			assert_eq!(request.url, "https://lobste.rs/t/programming.json");
			Fetched::json(&json!([]))
		})
		.unwrap();
		assert_eq!(tag.title.as_deref(), Some("Lobste.rs Tag: programming"));
		assert_eq!(tag.markdown, "# Lobste.rs Tag: programming\n\n");
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://lobste.rs/invalid", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/s/abc", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://lobste.rs/", |_| Fetched::status(500)), None);
	}
}
