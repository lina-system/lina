//! Discourse topics and individual posts. The topic API identifies the forum
//! and supplies the thread, including raw Markdown on servers that expose it.

use std::{borrow::Cow, fmt};

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Fetched, NEGATIVE_PROBE_TTL_SECS, Site, arr_of, fetch,
	helpers::{Md, is_digits},
	html_to_markdown, is_conclusive_probe_status, iso_date, str_of, strs_of, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "discourse", open };

fn match_path(path: &str) -> Option<(&str, &str, bool)> {
	let segs: Vec<(usize, &str)> = path
		.split('/')
		.scan(0usize, |pos, s| {
			let start = *pos;
			*pos += s.len() + 1;
			Some((start, s))
		})
		.collect();
	fn clean_id(s: &str) -> &str {
		s.strip_suffix(".json").unwrap_or(s)
	}
	for i in 1..segs.len() {
		if segs[i].1 == "t" {
			for offset in [1, 2] {
				if let Some(&(_, raw)) = segs.get(i + offset)
					&& is_digits(clean_id(raw))
				{
					return Some((&path[..segs[i].0 - 1], clean_id(raw), false));
				}
			}
		}
	}
	for i in 1..segs.len() {
		if segs[i].1 == "posts"
			&& let Some(&(_, raw)) = segs.get(i + 1)
			&& is_digits(clean_id(raw))
		{
			return Some((&path[..segs[i].0 - 1], clean_id(raw), true));
		}
	}
	None
}

fn open(url: &Url, context: &Context) -> Option<Action> {
	if !matches!(url.scheme(), "http" | "https") {
		return None;
	}
	let (mount, id, is_post) = match_path(url.path())?;
	let base =
		format!("{}{}", url.origin().ascii_serialization(), mount.strip_suffix('/').unwrap_or(mount));
	let key = format!("discourse:{base}");
	if context.cache_get(&key).as_deref() == Some("no") {
		return None;
	}
	if is_post {
		fetch(Fetch::get(format!("{base}/posts/{id}.json?include_raw=1")), move |reply, ctx| {
			let post = api_json(&reply, ctx, &key)?;
			topic(&base, u64_of(&post, "topic_id").filter(|&id| id != 0)?, key, Some(post))
		})
	} else {
		topic(&base, id, key, None)
	}
}

fn topic(base: &str, id: impl fmt::Display, key: String, req: Option<Value>) -> Option<Action> {
	fetch(Fetch::get(format!("{base}/t/{id}.json?include_raw=1")), move |reply, ctx| {
		let data = api_json(&reply, ctx, &key)?;
		let title = str_of(&data, "title").or_else(|| str_of(&data, "fancy_title"))?;
		ctx.cache_put(&key, "yes".to_owned(), u64::MAX);
		render(&data, title, req.as_ref()).done("discourse-api", title, "Fetched via Discourse API")
	})
}

/// Read even the bodies of conclusive failures: an API error with JSON is
/// not evidence that the forum lacks the API (e.g. a deleted topic).
fn api_json(reply: &Fetched, context: &Context, key: &str) -> Option<Value> {
	if !is_conclusive_probe_status(reply.status) {
		return None;
	}
	let body = reply
		.body
		.strip_prefix(b"\xef\xbb\xbf")
		.unwrap_or(&reply.body);
	match serde_json::from_slice::<Value>(body) {
		Ok(v) if !reply.ok() && !v.is_null() => None,
		Ok(v)
			if !matches!(v, Value::Null | Value::Bool(false))
				&& v.as_f64() != Some(0.0)
				&& v.as_str() != Some("") =>
		{
			Some(v)
		},
		_ => {
			context.cache_put(key, "no".to_owned(), NEGATIVE_PROBE_TTL_SECS);
			None
		},
	}
}

fn render(topic: &Value, title: &str, requested: Option<&Value>) -> Md {
	let stream = topic
		.get("post_stream")
		.map_or(&[][..], |s| arr_of(s, "posts"));
	let requested = requested.filter(|p| !stream.iter().any(|s| s.get("id") == p.get("id")));
	let mut posts = requested.into_iter().chain(stream).take(20).peekable();
	let mut md = Md::new(title);
	let stats: Vec<(&str, Option<String>)> =
		[("id", "Topic ID"), ("posts_count", "Posts"), ("views", "Views"), ("like_count", "Likes")]
			.into_iter()
			.filter_map(|(k, l)| Some((l, Some(u64_of(topic, k)?.to_string()))))
			.collect();
	if !stats.is_empty() {
		let mut first = true;
		for (label, val) in stats {
			if !first {
				md.raw(" | ");
			}
			first = false;
			md.fmt(format_args!("**{label}:** {}", val.unwrap_or_default()));
		}
		md.nl();
	}
	let cat = topic.get("category");
	let cat_name = cat
		.and_then(|c| str_of(c, "name"))
		.or_else(|| str_of(topic, "category_slug"));
	let cat_id = cat
		.and_then(|c| u64_of(c, "id"))
		.or_else(|| u64_of(topic, "category_id"));
	if cat_name.is_some() || cat_id.is_some() {
		md.raw("**Category:**");
		if let Some(name) = cat_name {
			md.fmt(format_args!(" {name}"));
		}
		if let Some(id) = cat_id {
			md.fmt(format_args!(" #{id}"));
		}
		md.nl();
	}
	md.list_kv("Tags", &strs_of(topic, "tags"));
	let creator = topic
		.get("details")
		.and_then(|d| d.get("created_by"))
		.and_then(author);
	let created_at = str_of(topic, "created_at");
	if creator.is_some() || created_at.is_some() {
		md.fmt(format_args!(
			"**Created by:** {} - {}\n",
			creator.as_deref().unwrap_or("unknown"),
			created_at.and_then(iso_date).unwrap_or_default()
		));
	}
	md.nl();
	let excerpt = str_of(topic, "excerpt").map(|h| html_to_markdown(h, None));
	let mut first_body = excerpt
		.is_none()
		.then(|| posts.peek().copied().map(post_body))
		.flatten();
	if let Some(desc) = excerpt
		.as_deref()
		.or(first_body.as_deref())
		.filter(|s| !s.is_empty())
	{
		md.fmt(format_args!("## Description\n\n{desc}\n\n"));
	}
	if posts.peek().is_some() {
		md.raw("## Posts\n\n");
	}
	for post in posts {
		let label = u64_of(post, "post_number")
			.or_else(|| u64_of(post, "id"))
			.unwrap_or(0);
		let body = first_body.take().unwrap_or_else(|| post_body(post));
		md.fmt(format_args!(
			"### Post {label} - {} - {} - Likes: {}\n\n{}\n\n---\n\n",
			author(post).unwrap_or_else(|| "unknown".to_owned()),
			str_of(post, "created_at")
				.and_then(iso_date)
				.unwrap_or_default(),
			u64_of(post, "like_count").unwrap_or(0),
			if body.is_empty() {
				"_No content available._"
			} else {
				body.as_ref()
			}
		));
	}
	md
}

fn author(user: &Value) -> Option<String> {
	match (str_of(user, "name"), str_of(user, "username")) {
		(Some(n), Some(u)) if n != u => Some(format!("{n} (@{u})")),
		(_, Some(u)) => Some(format!("@{u}")),
		(Some(n), None) => Some(n.to_owned()),
		(None, None) => None,
	}
}

fn post_body(post: &Value) -> Cow<'_, str> {
	if let Some(raw) = str_of(post, "raw") {
		return Cow::Borrowed(raw);
	}
	str_of(post, "cooked").map_or(Cow::Borrowed(""), |h| Cow::Owned(html_to_markdown(h, None)))
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{
		Cache, Fetched,
		testing::{run, run_with},
	};

	#[test]
	fn a_mounted_post_reads_its_topic_and_keeps_a_post_missing_from_the_stream() {
		let post = json!({
			"id": 45, "topic_id": 12, "post_number": 3, "name": "Alice", "username": "alice",
			"raw": "**Raw reply**", "cooked": "<p>Ignored</p>", "created_at": "2026-01-02T00:00:00Z",
		});
		let thread = json!({
			"id": 12, "title": "Topic", "posts_count": 3, "views": 42, "category": {"id": 1, "name": "Help"}, "tags": ["help", "rust"],
			"post_stream": {"posts": [{"id": 20, "post_number": 1, "username": "bob", "cooked": "<p>Original post</p>"}]}
		});
		let mut requests = Vec::new();
		let done = run("https://forum.test/community/posts/45.json", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/posts/") {
				Fetched::json(&post)
			} else {
				Fetched::json(&thread)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://forum.test/community/posts/45.json?include_raw=1",
			"https://forum.test/community/t/12.json?include_raw=1",
		]);
		assert_eq!(done.method, "discourse-api");
		assert!(
			done
				.markdown
				.contains("**Category:** Help #1\n**Tags:** help, rust")
		);
		assert!(done.markdown.contains(
			"## Description\n\n**Raw reply**\n\n## Posts\n\n### Post 3 - Alice (@alice) - 2026-01-02"
		));
		assert!(done.markdown.contains("Original post") && !done.markdown.contains("Ignored"));
	}

	#[test]
	fn a_non_json_404_prevents_topic_reads_until_ten_minutes_have_elapsed() {
		let cache = Cache::isolated();
		let start = 1_767_225_600_000;
		for (id, elapsed, expected_calls) in [(1, 0, 1), (2, 599_999, 0), (3, 600_000, 1)] {
			let mut calls = 0;
			let done = run_with(
				&format!("https://html-404.test/t/slug/{id}"),
				|setup| {
					setup.cache = cache.clone();
					setup.now_ms = start + elapsed;
				},
				|request| {
					calls += 1;
					assert_eq!(request.url, format!("https://html-404.test/t/{id}.json?include_raw=1"));
					Fetched { status: 404, ..Fetched::text("text/html", "<html>Not found</html>") }
				},
			);
			assert_eq!(done, None);
			assert_eq!(calls, expected_calls);
		}
	}

	#[test]
	fn a_deleted_topic_returning_json_does_not_disable_other_topics() {
		let cache = Cache::isolated();
		let mut calls = 0;
		for id in [1, 2] {
			let done = run_with(
				&format!("https://json-404.test/t/slug/{id}"),
				|setup| setup.cache = cache.clone(),
				|_| {
					calls += 1;
					Fetched { status: 404, ..Fetched::json(&json!({"errors": ["not found"]})) }
				},
			);
			assert_eq!(done, None);
		}
		assert_eq!(calls, 2);
	}

	#[test]
	fn a_topic_list_has_no_individual_thread_to_fetch() {
		assert_eq!(run("https://forum.test/latest", |_| panic!("no fetch expected")), None);
	}
}
